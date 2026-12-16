#![no_main]

use kernel_core::vmspace::{PAGE_SIZE, Placement, Prot, VmSpace};
use libfuzzer_sys::fuzz_target;

/// Start of the window used by the fuzzer: the x86-64 user window base.
const BASE: u64 = 1 << 32;
/// Pages in the window. Small, so that requests collide and split and merge often.
const PAGES: u64 = 256;
/// Each operation is five bytes: kind, page, skew, length, protection.
const OPERATION: usize = 5;

// Drives random reserve, map, MAP_FIXED, MAP_FIXED_NOREPLACE, munmap and mprotect
// sequences against one window. After every call the region map must stay consistent,
// a refused call must change nothing, and a successful call must show its effect.
fuzz_target!(|data: &[u8]| {
    let Some((&limit, operations)) = data.split_first() else {
        return;
    };
    let Ok(mut space) = VmSpace::new(BASE, BASE + PAGES * PAGE_SIZE, u64::from(limit) * PAGE_SIZE)
    else {
        return;
    };
    for operation in operations.chunks_exact(OPERATION) {
        let [kind, page, skew, pages, protection] = [
            operation[0],
            operation[1],
            operation[2],
            operation[3],
            operation[4],
        ];
        // Pages past the window end exercise the out-of-window paths too.
        let address = BASE + u64::from(page) % (PAGES + 8) * PAGE_SIZE + u64::from(skew & 1);
        let length = if pages == 0xff {
            u64::MAX
        } else {
            u64::from(pages & 0x3f) * PAGE_SIZE
        };
        // Protections above 7 are refused at the system call, before the map sees them.
        let Some(prot) = Prot::from_bits(u64::from(protection & 0x0f)) else {
            continue;
        };
        let before = space.clone();
        match kind % 7 {
            0 => check_map(
                &mut space,
                &before,
                Placement::Any { hint: None },
                length,
                prot,
            ),
            1 => check_map(
                &mut space,
                &before,
                Placement::Any {
                    hint: Some(address),
                },
                length,
                prot,
            ),
            2 => check_fixed(
                &mut space,
                &before,
                Placement::Fixed(address),
                address,
                length,
                prot,
            ),
            3 => check_fixed(
                &mut space,
                &before,
                Placement::FixedNoReplace(address),
                address,
                length,
                prot,
            ),
            4 => {
                let result = space.unmap(address, length);
                assert!(space.is_consistent());
                match result {
                    Ok(()) => {
                        for offset in pages_in(address, length) {
                            assert!(space.region_at(offset).is_none());
                        }
                    }
                    Err(_) => assert_eq!(space, before),
                }
            }
            5 => {
                let result = space.protect(address, length, prot);
                assert!(space.is_consistent());
                match result {
                    Ok(()) => {
                        for offset in pages_in(address, length) {
                            assert_eq!(
                                space.region_at(offset).map(|region| region.prot),
                                Some(prot)
                            );
                        }
                    }
                    Err(_) => assert_eq!(space, before),
                }
            }
            _ => {
                if let Some(region) = space.region_at(address) {
                    assert!(region.start <= address && address < region.end);
                }
            }
        }
    }
});

/// Checks a map call whose start address the kernel chooses.
fn check_map(space: &mut VmSpace, before: &VmSpace, placement: Placement, length: u64, prot: Prot) {
    let result = space.map(placement, length, prot);
    assert!(space.is_consistent());
    match result {
        Ok(start) => {
            assert!(start >= BASE && start.is_multiple_of(PAGE_SIZE));
            let region = space.region_at(start).expect("a mapped start has a region");
            assert_eq!(region.prot, prot);
        }
        Err(_) => assert_eq!(*space, *before),
    }
}

/// Checks a map call at a fixed address: success returns that address and maps its pages.
fn check_fixed(
    space: &mut VmSpace,
    before: &VmSpace,
    placement: Placement,
    address: u64,
    length: u64,
    prot: Prot,
) {
    let result = space.map(placement, length, prot);
    assert!(space.is_consistent());
    match result {
        Ok(start) => {
            assert_eq!(start, address);
            for offset in pages_in(address, length) {
                assert_eq!(
                    space.region_at(offset).map(|region| region.prot),
                    Some(prot)
                );
            }
        }
        Err(_) => assert_eq!(*space, *before),
    }
}

/// The page starts covered by `[address, address + length)`, bounded to the window so
/// that a huge length does not turn into a huge loop.
fn pages_in(address: u64, length: u64) -> impl Iterator<Item = u64> {
    let end = address.saturating_add(length).min(BASE + PAGES * PAGE_SIZE);
    (address..end).step_by(PAGE_SIZE as usize).take(64)
}
