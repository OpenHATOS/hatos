#![allow(unsafe_code)]

use core::sync::atomic::{AtomicUsize, Ordering};
use hatos_pe::RuntimeFunction;

/// Windows exception status codes.
pub const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
pub const STATUS_IN_PAGE_ERROR: u32 = 0xC000_0006;
pub const STATUS_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
pub const STATUS_INTEGER_DIVIDE_BY_ZERO: u32 = 0xC000_0094;
pub const STATUS_STACK_OVERFLOW: u32 = 0xC000_00FD;

pub const EXCEPTION_NONCONTINUABLE: u32 = 0x01;
pub const EXCEPTION_UNWINDING: u32 = 0x02;
pub const EXCEPTION_EXIT_UNWIND: u32 = 0x04;
pub const EXCEPTION_TARGET_UNWIND: u32 = 0x20;
pub const EXCEPTION_UNWIND_MASK: u32 =
    EXCEPTION_UNWINDING | EXCEPTION_EXIT_UNWIND | EXCEPTION_TARGET_UNWIND;

pub const EXCEPTION_CONTINUE_EXECUTION: u32 = 0;
pub const EXCEPTION_CONTINUE_SEARCH: u32 = 1;

const UNW_FLAG_EHANDLER: u8 = 0x01;
const UNW_FLAG_UHANDLER: u8 = 0x02;
const UNW_FLAG_CHAININFO: u8 = 0x04;

/// Windows x64 `EXCEPTION_RECORD` (152 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ExceptionRecord {
    pub exception_code: u32,
    pub exception_flags: u32,
    pub exception_record: u64,
    pub exception_address: u64,
    pub number_parameters: u32,
    pub pad: u32,
    pub exception_information: [u64; 15],
}

/// Windows x64 `CONTEXT` (1232 bytes, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct WinContext {
    pub p1_home: u64,
    pub p2_home: u64,
    pub p3_home: u64,
    pub p4_home: u64,
    pub p5_home: u64,
    pub p6_home: u64,
    pub context_flags: u32,
    pub mx_csr: u32,
    pub seg_cs: u16,
    pub seg_ds: u16,
    pub seg_es: u16,
    pub seg_fs: u16,
    pub seg_gs: u16,
    pub seg_ss: u16,
    pub eflags: u32,
    pub dr0: u64,
    pub dr1: u64,
    pub dr2: u64,
    pub dr3: u64,
    pub dr6: u64,
    pub dr7: u64,
    pub rax: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rbx: u64,
    pub rsp: u64,
    pub rbp: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub flt_save: [u8; 512],
    pub vector_register: [[u64; 2]; 26],
    pub vector_control: u64,
    pub debug_control: u64,
    pub last_branch_to_rip: u64,
    pub last_branch_from_rip: u64,
    pub last_exception_to_rip: u64,
    pub last_exception_from_rip: u64,
}

impl Default for WinContext {
    fn default() -> Self {
        // SAFETY: All-zeroes is a valid initial representation for `WinContext`.
        unsafe { core::mem::zeroed() }
    }
}

impl WinContext {
    /// Read/write a general-purpose register by Windows x64 register index (0..16).
    #[must_use]
    pub const fn gpr(&self, idx: u8) -> u64 {
        match idx {
            0 => self.rax,
            1 => self.rcx,
            2 => self.rdx,
            3 => self.rbx,
            4 => self.rsp,
            5 => self.rbp,
            6 => self.rsi,
            7 => self.rdi,
            8 => self.r8,
            9 => self.r9,
            10 => self.r10,
            11 => self.r11,
            12 => self.r12,
            13 => self.r13,
            14 => self.r14,
            15 => self.r15,
            _ => 0,
        }
    }

    pub const fn set_gpr(&mut self, idx: u8, val: u64) {
        match idx {
            0 => self.rax = val,
            1 => self.rcx = val,
            2 => self.rdx = val,
            3 => self.rbx = val,
            4 => self.rsp = val,
            5 => self.rbp = val,
            6 => self.rsi = val,
            7 => self.rdi = val,
            8 => self.r8 = val,
            9 => self.r9 = val,
            10 => self.r10 = val,
            11 => self.r11 = val,
            12 => self.r12 = val,
            13 => self.r13 = val,
            14 => self.r14 = val,
            15 => self.r15 = val,
            _ => {}
        }
    }
}

/// Windows x64 `DISPATCHER_CONTEXT`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DispatcherContext {
    pub control_pc: u64,
    pub image_base: u64,
    pub function_entry: u64,
    pub establisher_frame: u64,
    pub target_ip: u64,
    pub context_record: u64,
    pub language_handler: u64,
    pub handler_data: u64,
    pub history_table: u64,
    pub scope_index: u32,
    pub fill0: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ExceptionPointers {
    exception_record: u64,
    context_record: u64,
}

#[derive(Clone, Copy)]
struct RegisteredTable {
    image_base: u64,
    size_of_image: u32,
    pdata_addr: u64,
    count: usize,
}

const MAX_TABLES: usize = 64;
static TABLE_COUNT: AtomicUsize = AtomicUsize::new(0);
static mut TABLES: [RegisteredTable; MAX_TABLES] = [RegisteredTable {
    image_base: 0,
    size_of_image: 0,
    pdata_addr: 0,
    count: 0,
}; MAX_TABLES];

/// Register a mapped module's `.pdata` runtime function table for signal-safe SEH lookup.
pub fn register_function_table(
    image_base: u64,
    size_of_image: u32,
    pdata_rva: u32,
    pdata_size: u32,
) {
    let idx = TABLE_COUNT.load(Ordering::Acquire);
    if idx >= MAX_TABLES || pdata_rva == 0 || pdata_size < 12 {
        return;
    }
    let count = (pdata_size / 12) as usize;
    let pdata_addr = image_base + u64::from(pdata_rva);
    // SAFETY: Single-writer registration during module load before guest execution;
    // `TABLE_COUNT` release-store publishes the entry to the signal handler.
    unsafe {
        TABLES[idx] = RegisteredTable {
            image_base,
            size_of_image,
            pdata_addr,
            count,
        };
    }
    TABLE_COUNT.store(idx + 1, Ordering::Release);
}

/// Signal-safe `.pdata` lookup by instruction pointer `pc`.
#[must_use]
pub fn lookup_function_entry(pc: u64) -> Option<(u64, u32, RuntimeFunction)> {
    let n = TABLE_COUNT.load(Ordering::Acquire).min(MAX_TABLES);
    // SAFETY: `0..n` entries were published with Release ordering before `TABLE_COUNT` incremented.
    let tables = unsafe {
        core::slice::from_raw_parts(core::ptr::addr_of!(TABLES).cast::<RegisteredTable>(), n)
    };
    for &t in tables {
        let end = t.image_base + u64::from(t.size_of_image);
        if pc >= t.image_base && pc < end {
            let rel_pc = u32::try_from(pc - t.image_base).ok()?;
            // SAFETY: `pdata_addr` points to `t.count` 12-byte `RuntimeFunction`s in mapped `.pdata`.
            let slice = unsafe {
                core::slice::from_raw_parts(t.pdata_addr as *const RuntimeFunction, t.count)
            };
            if let Some(rf) = hatos_pe::lookup_runtime_function(slice, rel_pc) {
                return Some((t.image_base, t.size_of_image, rf));
            }
        }
    }
    None
}

/// Signal-safe x64 virtual unwind of one frame using `UNWIND_INFO` in mapped memory.
///
/// Returns `(establisher_frame, language_handler_va, handler_data_va)`.
///
/// # Safety
/// `ctx` must hold valid guest register state and `image_base..image_base+size_of_image` must be mapped.
pub unsafe fn virtual_unwind(
    image_base: u64,
    size_of_image: u32,
    rf: RuntimeFunction,
    ctx: &mut WinContext,
) -> (u64, u64, u64) {
    let mut cur_rf = rf;
    let mut handler_va = 0u64;
    let mut handler_data_va = 0u64;
    let mut establisher_frame = ctx.rsp;

    for _depth in 0..16 {
        let u_rva = cur_rf.unwind_info_address;
        if u_rva.saturating_add(4) > size_of_image {
            break;
        }
        let u_ptr = (image_base + u64::from(u_rva)) as *const u8;
        // SAFETY: Bounds checked against `size_of_image`.
        let (ver_flags, _prolog_sz, count_codes, frame_reg_off) = unsafe {
            (
                *u_ptr,
                *u_ptr.add(1),
                usize::from(*u_ptr.add(2)),
                *u_ptr.add(3),
            )
        };
        let flags = ver_flags >> 3;
        let frame_reg = frame_reg_off & 0x0F;
        let frame_off = u64::from(frame_reg_off >> 4) * 16;
        if frame_reg != 0 {
            establisher_frame = ctx.gpr(frame_reg).saturating_sub(frame_off);
        }

        let codes_bytes = count_codes * 2;
        let aligned_codes = (count_codes + (count_codes & 1)) * 2;
        if u_rva.saturating_add(4 + u32::try_from(aligned_codes).unwrap_or(0)) > size_of_image {
            break;
        }
        // SAFETY: `codes_bytes` within bounds.
        let codes = unsafe { core::slice::from_raw_parts(u_ptr.add(4), codes_bytes) };
        let rel_pc = ctx.rip.saturating_sub(image_base);
        let prolog_off_now = rel_pc.saturating_sub(u64::from(cur_rf.begin_address));

        let mut i = 0usize;
        while i < count_codes {
            let (consumed, mach_done) =
                // SAFETY: `codes` is within mapped `UNWIND_INFO` bounds and `ctx.rsp` is guest stack.
                unsafe { apply_unwind_op(codes, i, count_codes, prolog_off_now, frame_reg, frame_off, ctx) };
            if mach_done {
                return (establisher_frame, handler_va, handler_data_va);
            }
            i += consumed;
        }

        let tail_off = 4 + aligned_codes;
        if (flags & UNW_FLAG_CHAININFO) != 0 {
            if u_rva as usize + tail_off + 12 <= size_of_image as usize {
                // SAFETY: `tail_off + 12` within image bounds.
                cur_rf = unsafe { *(u_ptr.add(tail_off).cast::<RuntimeFunction>()) };
                continue;
            }
            break;
        }
        if (flags & (UNW_FLAG_EHANDLER | UNW_FLAG_UHANDLER)) != 0
            && u_rva as usize + tail_off + 4 <= size_of_image as usize
        {
            // SAFETY: `tail_off + 4` within image bounds.
            let h_rva = unsafe { u_ptr.add(tail_off).cast::<u32>().read_unaligned() };
            handler_va = image_base + u64::from(h_rva);
            handler_data_va = image_base + u64::from(u_rva) + tail_off as u64 + 4;
        }
        break;
    }

    // Pop return address
    // SAFETY: Guest stack pointer `ctx.rsp` holds return address.
    let ret_ip = unsafe { (ctx.rsp as *const u64).read_unaligned() };
    ctx.rsp = ctx.rsp.wrapping_add(8);
    ctx.rip = ret_ip;

    (establisher_frame, handler_va, handler_data_va)
}

unsafe fn apply_unwind_op(
    codes: &[u8],
    i: usize,
    count_codes: usize,
    prolog_off_now: u64,
    frame_reg: u8,
    frame_off: u64,
    ctx: &mut WinContext,
) -> (usize, bool) {
    let code_off = u64::from(codes[i * 2]);
    let op_byte = codes[i * 2 + 1];
    let op_code = op_byte & 0x0F;
    let op_info = op_byte >> 4;
    let active = prolog_off_now >= code_off;
    match op_code {
        0 => {
            if active {
                // SAFETY: `ctx.rsp` points to the saved register slot on the guest stack.
                let val = unsafe { (ctx.rsp as *const u64).read_unaligned() };
                ctx.set_gpr(op_info, val);
                ctx.rsp = ctx.rsp.wrapping_add(8);
            }
            (1, false)
        }
        1 if op_info == 0 => {
            if i + 1 < count_codes && active {
                let sz = u64::from(u16::from_le_bytes([
                    codes[(i + 1) * 2],
                    codes[(i + 1) * 2 + 1],
                ])) * 8;
                ctx.rsp = ctx.rsp.wrapping_add(sz);
            }
            (2, false)
        }
        1 => {
            if i + 2 < count_codes && active {
                let sz = u64::from(u32::from_le_bytes([
                    codes[(i + 1) * 2],
                    codes[(i + 1) * 2 + 1],
                    codes[(i + 2) * 2],
                    codes[(i + 2) * 2 + 1],
                ]));
                ctx.rsp = ctx.rsp.wrapping_add(sz);
            }
            (3, false)
        }
        2 => {
            if active {
                ctx.rsp = ctx.rsp.wrapping_add(u64::from(op_info) * 8 + 8);
            }
            (1, false)
        }
        3 => {
            if active && frame_reg != 0 {
                ctx.rsp = ctx.gpr(frame_reg).saturating_sub(frame_off);
            }
            (1, false)
        }
        4 => {
            if i + 1 < count_codes && active {
                let off = u64::from(u16::from_le_bytes([
                    codes[(i + 1) * 2],
                    codes[(i + 1) * 2 + 1],
                ])) * 8;
                // SAFETY: `ctx.rsp + off` points to the saved register slot on the guest stack.
                let val = unsafe { ((ctx.rsp + off) as *const u64).read_unaligned() };
                ctx.set_gpr(op_info, val);
            }
            (2, false)
        }
        5 => {
            if i + 2 < count_codes && active {
                let off = u64::from(u32::from_le_bytes([
                    codes[(i + 1) * 2],
                    codes[(i + 1) * 2 + 1],
                    codes[(i + 2) * 2],
                    codes[(i + 2) * 2 + 1],
                ]));
                // SAFETY: `ctx.rsp + off` points to the saved register slot on the guest stack.
                let val = unsafe { ((ctx.rsp + off) as *const u64).read_unaligned() };
                ctx.set_gpr(op_info, val);
            }
            (3, false)
        }
        8 => (2, false),
        9 => (3, false),
        10 if active => {
            let skip = if op_info != 0 { 8u64 } else { 0 };
            // SAFETY: Machine frame on guest stack holds saved RIP and RSP.
            let mach_rip = unsafe { ((ctx.rsp + skip) as *const u64).read_unaligned() };
            // SAFETY: Machine frame on guest stack holds saved RSP at +24.
            let mach_rsp = unsafe { ((ctx.rsp + skip + 24) as *const u64).read_unaligned() };
            ctx.rip = mach_rip;
            ctx.rsp = mach_rsp;
            (1, true)
        }
        _ => (1, false),
    }
}

/// Resume execution directly into a `WinContext` (never returns).
///
/// # Safety
/// `ctx` must hold a valid guest `Rip`, `Rsp`, and registers.
pub unsafe fn restore_context_and_jump(ctx: &WinContext) -> ! {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: Restores all general-purpose registers from `ctx` and jumps to `ctx.rip`.
    unsafe {
        core::arch::asm!(
            "mov rbx, [rdi + 0x90]",
            "mov rbp, [rdi + 0xA0]",
            "mov rsi, [rdi + 0xA8]",
            "mov r12, [rdi + 0xD8]",
            "mov r13, [rdi + 0xE0]",
            "mov r14, [rdi + 0xE8]",
            "mov r15, [rdi + 0xF0]",
            "mov rsp, [rdi + 0x98]",
            "mov rax, [rdi + 0x78]",
            "mov rcx, [rdi + 0x80]",
            "mov rdx, [rdi + 0x88]",
            "mov r8,  [rdi + 0xB8]",
            "mov r9,  [rdi + 0xC0]",
            "mov r10, [rdi + 0xC8]",
            "mov r11, [rdi + 0xD0]",
            "push qword ptr [rdi + 0xF8]",
            "mov rdi, [rdi + 0xB0]",
            "ret",
            in("rdi") core::ptr::from_ref::<WinContext>(ctx),
            options(noreturn)
        );
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = ctx;
        std::process::abort();
    }
}

/// Capture the caller's x64 `WinContext` for `RtlRaiseException` / `RtlUnwind`.
///
/// # Safety
/// `ctx` must be a valid writable `WinContext` reference.
#[cfg(target_arch = "x86_64")]
#[inline(never)]
pub unsafe fn capture_context(ctx: &mut WinContext) {
    // SAFETY: Writes current GPRs, RSP, and return RIP into `ctx`.
    unsafe {
        core::arch::asm!(
            "mov [rdi + 0x78], rax",
            "mov [rdi + 0x80], rcx",
            "mov [rdi + 0x88], rdx",
            "mov [rdi + 0x90], rbx",
            "lea rax, [rsp + 8]",
            "mov [rdi + 0x98], rax",
            "mov [rdi + 0xA0], rbp",
            "mov [rdi + 0xA8], rsi",
            "mov [rdi + 0xB0], rdi",
            "mov [rdi + 0xB8], r8",
            "mov [rdi + 0xC0], r9",
            "mov [rdi + 0xC8], r10",
            "mov [rdi + 0xD0], r11",
            "mov [rdi + 0xD8], r12",
            "mov [rdi + 0xE0], r13",
            "mov [rdi + 0xE8], r14",
            "mov [rdi + 0xF0], r15",
            "mov rax, [rsp]",
            "mov [rdi + 0xF8], rax",
            in("rdi") core::ptr::from_mut::<WinContext>(ctx),
            out("rax") _,
        );
    }
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".global hatos_win32_raise_exception_stub",
    "hatos_win32_raise_exception_stub:",
    // Win64 args: rcx=code, rdx=flags, r8=nargs, r9=args
    // Save guest Rip ([rsp]) and guest Rsp (rsp+8) and callee-saved regs into stack WinContext?
    // Even simpler: pass caller_rip = [rsp] and caller_rsp = rsp + 8 via SysV or win64 helper:
    // Allocate 1280 bytes (16-aligned; rsp is 8 mod 16 on entry, so sub 1288 aligns to 16).
    "sub rsp, 1288",
    "mov [rsp + 0x78], rax",
    "mov [rsp + 0x80], rcx",
    "mov [rsp + 0x88], rdx",
    "mov [rsp + 0x90], rbx",
    "lea rax, [rsp + 1288 + 8]",
    "mov [rsp + 0x98], rax",
    "mov [rsp + 0xA0], rbp",
    "mov [rsp + 0xA8], rsi",
    "mov [rsp + 0xB0], rdi",
    "mov [rsp + 0xB8], r8",
    "mov [rsp + 0xC0], r9",
    "mov [rsp + 0xC8], r10",
    "mov [rsp + 0xD0], r11",
    "mov [rsp + 0xD8], r12",
    "mov [rsp + 0xE0], r13",
    "mov [rsp + 0xE8], r14",
    "mov [rsp + 0xF0], r15",
    "mov rax, [rsp + 1288]",
    "sub rax, 1",
    "mov [rsp + 0xF8], rax",
    // SysV call: rdi=code(rcx), rsi=flags(rdx), rdx=nargs(r8), rcx=args(r9), r8=&ctx(rsp)
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rdx, r8",
    "mov rcx, r9",
    "mov r8, rsp",
    "call {inner}",
    // Should not return unless ExceptionContinueExecution:
    "add rsp, 1288",
    "ret",
    inner = sym raise_exception_with_ctx,
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    pub fn hatos_win32_raise_exception_stub();
}

extern "C" fn raise_exception_with_ctx(
    code: u32,
    flags: u32,
    num_args: u32,
    args: *const u64,
    ctx_ptr: *mut WinContext,
) {
    // SAFETY: `ctx_ptr` points to the initialized `WinContext` on the stub stack.
    let ctx = unsafe { &mut *ctx_ptr };
    let mut rec = ExceptionRecord {
        exception_code: code,
        exception_flags: flags,
        exception_address: ctx.rip,
        number_parameters: num_args.min(15),
        ..ExceptionRecord::default()
    };
    if !args.is_null() && rec.number_parameters > 0 {
        for i in 0..rec.number_parameters as usize {
            // SAFETY: Caller guarantees `args` has `num_args` u64 entries.
            rec.exception_information[i] = unsafe { args.add(i).read_unaligned() };
        }
    }
    if dispatch_exception(&mut rec, ctx) {
        // Restore original Rip (+1) if continuing execution
        ctx.rip = ctx.rip.wrapping_add(1);
        // SAFETY: Resumes execution at modified `WinContext`.
        unsafe { restore_context_and_jump(ctx) }
    }
    std::process::exit(code as i32);
}

/// Perform `RtlUnwindEx`: run intermediate unwind handlers up to `target_frame`, then resume at `target_ip`.
///
/// # Safety
/// Non-null `exception_record` and `context_record` pointers must be valid, aligned structs,
/// and `target_ip` (if non-zero) must be executable guest code.
pub unsafe extern "win64" fn rtl_unwind_ex(
    target_frame: u64,
    target_ip: u64,
    exception_record: *mut ExceptionRecord,
    return_value: u64,
    context_record: *mut WinContext,
    _history_table: u64,
) -> ! {
    let mut local_ctx = WinContext::default();
    let ctx = if context_record.is_null() {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: Captures current context if caller passed NULL.
        unsafe {
            capture_context(&mut local_ctx);
        }
        &mut local_ctx
    } else {
        // SAFETY: Caller passed a valid `WinContext` pointer.
        unsafe { &mut *context_record }
    };

    let mut local_rec = ExceptionRecord::default();
    let rec = if exception_record.is_null() {
        &mut local_rec
    } else {
        // SAFETY: Caller passed a valid `ExceptionRecord` pointer.
        unsafe { &mut *exception_record }
    };
    rec.exception_flags |= EXCEPTION_UNWINDING;

    for _ in 0..64 {
        let control_pc = ctx.rip;
        if control_pc == 0 {
            break;
        }
        let Some((image_base, size_of_image, rf)) = lookup_function_entry(control_pc) else {
            // Leaf function (no .pdata): pop return address from RSP.
            // SAFETY: `ctx.rsp` points to the return address of the leaf frame.
            let ret_ip = unsafe { (ctx.rsp as *const u64).read_unaligned() };
            ctx.rsp = ctx.rsp.wrapping_add(8);
            ctx.rip = ret_ip;
            continue;
        };
        let mut frame_ctx = *ctx;
        // SAFETY: Valid guest frame and mapped `.pdata`.
        let (establisher_frame, handler_va, handler_data_va) =
            unsafe { virtual_unwind(image_base, size_of_image, rf, &mut frame_ctx) };

        let is_target = target_frame != 0 && establisher_frame == target_frame;
        if is_target {
            rec.exception_flags |= EXCEPTION_TARGET_UNWIND;
        }
        if handler_va != 0 {
            let mut disp = DispatcherContext {
                control_pc,
                image_base,
                function_entry: (&raw const rf) as u64,
                establisher_frame,
                target_ip,
                context_record: core::ptr::from_mut::<WinContext>(ctx) as u64,
                language_handler: handler_va,
                handler_data: handler_data_va,
                history_table: 0,
                scope_index: 0,
                fill0: 0,
            };
            // SAFETY: `handler_va` is an `extern "win64"` language handler from `.pdata`.
            unsafe {
                let h: extern "win64" fn(
                    *mut ExceptionRecord,
                    u64,
                    *mut WinContext,
                    *mut DispatcherContext,
                ) -> u32 = core::mem::transmute(handler_va as usize);
                let _ = h(rec, establisher_frame, ctx, &raw mut disp);
            }
        }
        if is_target {
            ctx.rsp = establisher_frame;
            break;
        }
        *ctx = frame_ctx;
    }

    if target_ip != 0 {
        ctx.rip = target_ip;
    }
    ctx.rax = return_value;
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    // SAFETY: Unblock synchronous fault signals in case unwind was initiated from `signal_handler`.
    unsafe {
        let mut set: libc::sigset_t = core::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        for sig in [libc::SIGSEGV, libc::SIGFPE, libc::SIGILL, libc::SIGBUS] {
            libc::sigaddset(&raw mut set, sig);
        }
        let _ = libc::sigprocmask(libc::SIG_UNBLOCK, &raw const set, core::ptr::null_mut());
    }
    // SAFETY: Resumes execution in the target `__except` / unwind destination.
    unsafe { restore_context_and_jump(ctx) }
}

/// `ntdll!RtlUnwind` (calls `RtlUnwindEx` with `ContextRecord = NULL`).
///
/// # Safety
/// Non-null `exception_record` must point to a valid [`ExceptionRecord`], and `target_ip` must be executable.
pub unsafe extern "win64" fn rtl_unwind(
    target_frame: u64,
    target_ip: u64,
    exception_record: *mut ExceptionRecord,
    return_value: u64,
) -> ! {
    let mut ctx = WinContext::default();
    #[cfg(target_arch = "x86_64")]
    // SAFETY: Captures caller context for unwinding.
    unsafe {
        capture_context(&mut ctx);
    }
    // SAFETY: Caller guarantees valid `exception_record` and `target_ip`.
    unsafe {
        rtl_unwind_ex(
            target_frame,
            target_ip,
            exception_record,
            return_value,
            &raw mut ctx,
            0,
        )
    }
}

/// Dispatch an exception record + context through `.pdata` frames (signal-safe, no heap allocation).
///
/// Returns `true` if a handler returned `ExceptionContinueExecution` (caller should resume).
pub fn dispatch_exception(rec: &mut ExceptionRecord, ctx: &mut WinContext) -> bool {
    let mut walk_ctx = *ctx;
    for _ in 0..64 {
        let control_pc = walk_ctx.rip;
        if control_pc == 0 {
            break;
        }
        let Some((image_base, size_of_image, rf)) = lookup_function_entry(control_pc) else {
            // Leaf function (no .pdata): pop return address from RSP.
            // SAFETY: `walk_ctx.rsp` points to the return address of the leaf frame.
            let ret_ip = unsafe { (walk_ctx.rsp as *const u64).read_unaligned() };
            walk_ctx.rsp = walk_ctx.rsp.wrapping_add(8);
            walk_ctx.rip = ret_ip;
            continue;
        };
        let mut next_ctx = walk_ctx;
        // SAFETY: Valid mapped `.pdata` and guest stack.
        let (establisher_frame, handler_va, handler_data_va) =
            unsafe { virtual_unwind(image_base, size_of_image, rf, &mut next_ctx) };

        if handler_va != 0 {
            let mut disp = DispatcherContext {
                control_pc,
                image_base,
                function_entry: (&raw const rf) as u64,
                establisher_frame,
                target_ip: 0,
                context_record: core::ptr::from_mut::<WinContext>(ctx) as u64,
                language_handler: handler_va,
                handler_data: handler_data_va,
                history_table: 0,
                scope_index: 0,
                fill0: 0,
            };
            // SAFETY: `handler_va` is a valid win64 SEH language handler.
            let res = unsafe {
                let h: extern "win64" fn(
                    *mut ExceptionRecord,
                    u64,
                    *mut WinContext,
                    *mut DispatcherContext,
                ) -> u32 = core::mem::transmute(handler_va as usize);
                h(rec, establisher_frame, ctx, &raw mut disp)
            };
            if res == EXCEPTION_CONTINUE_EXECUTION {
                return true;
            }
        }
        walk_ctx = next_ctx;
    }
    false
}

/// Builtin `__C_specific_handler` for MSVC `-fms-extensions` `__try/__except/__finally`.
///
/// # Safety
/// Non-null pointers must refer to valid Windows SEH `EXCEPTION_RECORD`, `CONTEXT`, and `DISPATCHER_CONTEXT` structs.
pub unsafe extern "win64" fn c_specific_handler(
    exception_record: *mut ExceptionRecord,
    establisher_frame: u64,
    context_record: *mut WinContext,
    dispatcher_context: *mut DispatcherContext,
) -> u32 {
    if exception_record.is_null() || dispatcher_context.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: Pointers come from `dispatch_exception` / `rtl_unwind_ex`.
    let (rec, disp) = unsafe { (&mut *exception_record, &mut *dispatcher_context) };
    let rel_pc = disp.control_pc.saturating_sub(disp.image_base) as u32;
    let scope_ptr = disp.handler_data as *const u32;
    if scope_ptr.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // SAFETY: `handler_data` points to `SCOPE_TABLE { Count: u32, Records: [ScopeRecord; Count] }`.
    let count = unsafe { scope_ptr.read_unaligned() } as usize;
    // SAFETY: `scope_ptr.add(1)` points immediately after the `Count` field.
    let records_ptr = unsafe { scope_ptr.add(1).cast::<[u32; 4]>() };

    if (rec.exception_flags & EXCEPTION_UNWIND_MASK) == 0 {
        let mut ptrs = ExceptionPointers {
            exception_record: core::ptr::from_mut::<ExceptionRecord>(rec) as u64,
            context_record: context_record as u64,
        };
        for i in 0..count.min(256) {
            // SAFETY: `i < count` within `SCOPE_TABLE`.
            let [begin, end, handler, target] = unsafe { records_ptr.add(i).read_unaligned() };
            if rel_pc >= begin && rel_pc < end && target != 0 {
                let decision = if handler == 1 {
                    1i32
                } else {
                    let filter_va = disp.image_base + u64::from(handler);
                    // SAFETY: `filter_va` is a win64 exception filter `(ExceptionPointers*, EstablisherFrame) -> i32`.
                    unsafe {
                        let f: extern "win64" fn(*mut ExceptionPointers, u64) -> i32 =
                            core::mem::transmute(filter_va as usize);
                        f(&raw mut ptrs, establisher_frame)
                    }
                };
                if decision > 0 {
                    let target_va = disp.image_base + u64::from(target);
                    // SAFETY: `establisher_frame`, `target_va`, `rec`, and `context_record` are validated SEH targets.
                    unsafe {
                        rtl_unwind_ex(
                            establisher_frame,
                            target_va,
                            rec,
                            u64::from(rec.exception_code),
                            context_record,
                            0,
                        );
                    }
                } else if decision < 0 {
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
            }
        }
    } else {
        for i in 0..count.min(256) {
            // SAFETY: `i < count` within `SCOPE_TABLE`.
            let [begin, end, handler, target] = unsafe { records_ptr.add(i).read_unaligned() };
            if rel_pc >= begin && rel_pc < end && target == 0 && handler != 0 {
                let term_va = disp.image_base + u64::from(handler);
                // SAFETY: `term_va` is a win64 `__finally` termination handler `(abnormal: u8, EstablisherFrame)`.
                unsafe {
                    let f: extern "win64" fn(u8, u64) = core::mem::transmute(term_va as usize);
                    f(1, establisher_frame);
                }
            }
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// Install `sigaltstack` and `SA_SIGINFO | SA_ONSTACK` handlers for `SIGSEGV`, `SIGFPE`, `SIGILL`, `SIGBUS`.
pub fn install_signal_handlers() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    // SAFETY: Allocates a static 64 KiB signal alternate stack and registers signal-safe handlers.
    unsafe {
        const ALT_STACK_SIZE: usize = 64 * 1024;
        static mut ALT_STACK: [u8; ALT_STACK_SIZE] = [0; ALT_STACK_SIZE];
        let ss = libc::stack_t {
            ss_sp: core::ptr::addr_of_mut!(ALT_STACK).cast::<libc::c_void>(),
            ss_flags: 0,
            ss_size: ALT_STACK_SIZE,
        };
        let _ = libc::sigaltstack(&raw const ss, core::ptr::null_mut());

        let mut sa: libc::sigaction = core::mem::zeroed();
        sa.sa_sigaction = signal_handler as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_NODEFER;
        libc::sigemptyset(&raw mut sa.sa_mask);

        for sig in [libc::SIGSEGV, libc::SIGFPE, libc::SIGILL, libc::SIGBUS] {
            let _ = libc::sigaction(sig, &raw const sa, core::ptr::null_mut());
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe extern "C" fn signal_handler(
    sig: libc::c_int,
    _info: *mut libc::siginfo_t,
    ucontext: *mut libc::c_void,
) {
    if ucontext.is_null() {
        // SAFETY: Async-signal-safe `_exit`.
        unsafe { libc::_exit(128 + sig) };
    }
    // SAFETY: `ucontext` is a Linux x86-64 `ucontext_t` provided by the kernel.
    let uctx = unsafe { &mut *(ucontext.cast::<libc::ucontext_t>()) };
    let gregs = &mut uctx.uc_mcontext.gregs;

    let mut ctx = WinContext {
        rax: gregs[libc::REG_RAX as usize] as u64,
        rcx: gregs[libc::REG_RCX as usize] as u64,
        rdx: gregs[libc::REG_RDX as usize] as u64,
        rbx: gregs[libc::REG_RBX as usize] as u64,
        rsp: gregs[libc::REG_RSP as usize] as u64,
        rbp: gregs[libc::REG_RBP as usize] as u64,
        rsi: gregs[libc::REG_RSI as usize] as u64,
        rdi: gregs[libc::REG_RDI as usize] as u64,
        r8: gregs[libc::REG_R8 as usize] as u64,
        r9: gregs[libc::REG_R9 as usize] as u64,
        r10: gregs[libc::REG_R10 as usize] as u64,
        r11: gregs[libc::REG_R11 as usize] as u64,
        r12: gregs[libc::REG_R12 as usize] as u64,
        r13: gregs[libc::REG_R13 as usize] as u64,
        r14: gregs[libc::REG_R14 as usize] as u64,
        r15: gregs[libc::REG_R15 as usize] as u64,
        rip: gregs[libc::REG_RIP as usize] as u64,
        eflags: gregs[libc::REG_EFL as usize] as u32,
        ..WinContext::default()
    };

    let code = match sig {
        libc::SIGSEGV => STATUS_ACCESS_VIOLATION,
        libc::SIGFPE => STATUS_INTEGER_DIVIDE_BY_ZERO,
        libc::SIGILL => STATUS_ILLEGAL_INSTRUCTION,
        libc::SIGBUS => STATUS_IN_PAGE_ERROR,
        _ => STATUS_ACCESS_VIOLATION,
    };

    let mut rec = ExceptionRecord {
        exception_code: code,
        exception_address: ctx.rip,
        ..ExceptionRecord::default()
    };

    if dispatch_exception(&mut rec, &mut ctx) {
        gregs[libc::REG_RAX as usize] = ctx.rax as libc::greg_t;
        gregs[libc::REG_RCX as usize] = ctx.rcx as libc::greg_t;
        gregs[libc::REG_RDX as usize] = ctx.rdx as libc::greg_t;
        gregs[libc::REG_RBX as usize] = ctx.rbx as libc::greg_t;
        gregs[libc::REG_RSP as usize] = ctx.rsp as libc::greg_t;
        gregs[libc::REG_RBP as usize] = ctx.rbp as libc::greg_t;
        gregs[libc::REG_RSI as usize] = ctx.rsi as libc::greg_t;
        gregs[libc::REG_RDI as usize] = ctx.rdi as libc::greg_t;
        gregs[libc::REG_R8 as usize] = ctx.r8 as libc::greg_t;
        gregs[libc::REG_R9 as usize] = ctx.r9 as libc::greg_t;
        gregs[libc::REG_R10 as usize] = ctx.r10 as libc::greg_t;
        gregs[libc::REG_R11 as usize] = ctx.r11 as libc::greg_t;
        gregs[libc::REG_R12 as usize] = ctx.r12 as libc::greg_t;
        gregs[libc::REG_R13 as usize] = ctx.r13 as libc::greg_t;
        gregs[libc::REG_R14 as usize] = ctx.r14 as libc::greg_t;
        gregs[libc::REG_R15 as usize] = ctx.r15 as libc::greg_t;
        gregs[libc::REG_RIP as usize] = ctx.rip as libc::greg_t;
        gregs[libc::REG_EFL as usize] = libc::greg_t::from(ctx.eflags);
        return;
    }

    // Unhandled fault: terminate cleanly with signal exit status.
    // SAFETY: Async-signal-safe `_exit`.
    unsafe {
        libc::_exit(128 + sig);
    }
}
