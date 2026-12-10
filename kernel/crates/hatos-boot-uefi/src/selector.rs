extern crate alloc;

use self::alloc::vec::Vec;
use crate::env::{ActiveCopy, EnvStore};
use core::mem::{MaybeUninit, size_of_val};
use uefi::{
    CStr16, Handle, Result, Status,
    boot::{self, LoadImageSource, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol},
    cstr16, entry, println,
    proto::{
        BootPolicy,
        device_path::{DevicePath, DevicePathNode, build, media},
        loaded_image::LoadedImage,
        media::block::BlockIO,
    },
};

const ENV_SIZE: usize = 16 * 1024;
const BOOT_ENV: u32 = 4;
const TRIAL_SLOT: &str = "hatos_trial_slot";
const TRIAL_LEFT: &str = "hatos_trial_left";
const CONFIRMED: &str = "hatos_confirmed_slot";

#[repr(align(4096))]
struct Block([u8; ENV_SIZE]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    A,
    B,
}

impl Slot {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "a" => Some(Self::A),
            "b" => Some(Self::B),
            _ => None,
        }
    }

    const fn bank(self) -> u32 {
        match self {
            Self::A => 2,
            Self::B => 3,
        }
    }

    const fn options(self, trial: bool) -> &'static CStr16 {
        match (self, trial) {
            (Self::A, false) => cstr16!("hatos.layout=uefi-ab hatos.root=LABEL=hatos-root-a"),
            (Self::B, false) => cstr16!("hatos.layout=uefi-ab hatos.root=LABEL=hatos-root-b"),
            (Self::A, true) => {
                cstr16!("hatos.layout=uefi-ab hatos.root=LABEL=hatos-root-a hatos.trial=1")
            }
            (Self::B, true) => {
                cstr16!("hatos.layout=uefi-ab hatos.root=LABEL=hatos-root-b hatos.trial=1")
            }
        }
    }
}

fn partition_number(node: &DevicePathNode) -> Option<u32> {
    let partition = <&media::HardDrive>::try_from(node).ok()?;
    (partition.partition_format() == media::PartitionFormat::GPT)
        .then(|| partition.partition_number())
}

fn device_path(handle: Handle) -> Result<ScopedProtocol<DevicePath>> {
    // SAFETY: Callers only read or copy the path before dropping the
    // protocol. They do not disconnect controllers while holding it.
    #[allow(unsafe_code)]
    unsafe {
        boot::open_protocol(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
}

fn sibling_partition(disk: &[&DevicePathNode], number: u32) -> Result<Handle> {
    for handle in boot::find_handles::<BlockIO>()? {
        let Ok(path) = device_path(handle) else {
            continue;
        };
        let mut nodes = path.node_iter();
        if disk.iter().all(|node| nodes.next() == Some(*node))
            && nodes.next().and_then(partition_number) == Some(number)
            && nodes.next().is_none()
        {
            return Ok(handle);
        }
    }
    Err(Status::NOT_FOUND.into())
}

fn select(handle: Handle) -> Result<(Slot, Option<Slot>)> {
    let mut device = boot::open_protocol_exclusive::<BlockIO>(handle)?;
    let media = device.media();
    let size = media.block_size() as usize;
    if !media.is_logical_partition()
        || !matches!(size, 512 | 4096)
        || media.io_align() > 4096
        || media.last_block() < (2 * ENV_SIZE / size - 1) as u64
    {
        return Err(Status::UNSUPPORTED.into());
    }
    let media_id = media.media_id();
    let second = (ENV_SIZE / size) as u64;
    let mut primary = Block([0; ENV_SIZE]);
    let mut redundant = Block([0; ENV_SIZE]);
    device.read_blocks(media_id, 0, &mut primary.0)?;
    device.read_blocks(media_id, second, &mut redundant.0)?;
    let (mut state, copy) =
        EnvStore::load_redundant(&primary.0, &redundant.0).map_err(|_| Status::CRC_ERROR)?;
    let confirmed = state
        .get(CONFIRMED)
        .and_then(Slot::parse)
        .ok_or(Status::NOT_FOUND)?;
    let Some(trial) = state
        .get(TRIAL_SLOT)
        .and_then(Slot::parse)
        .filter(|&slot| slot != confirmed && state.get(TRIAL_LEFT) == Some("1"))
    else {
        return Ok((confirmed, None));
    };
    let offset = match copy {
        ActiveCopy::Primary => second,
        ActiveCopy::Redundant => 0,
    };
    if state.set(TRIAL_LEFT, "0").is_err()
        || state.encode(&mut primary.0, true).is_err()
        || device.write_blocks(media_id, offset, &primary.0).is_err()
        || device.flush_blocks().is_err()
        || device
            .read_blocks(media_id, offset, &mut redundant.0)
            .is_err()
        || primary.0 != redundant.0
    {
        println!("HATOS UEFI: trial state was not saved, selecting confirmed bank");
        return Ok((confirmed, None));
    }
    Ok((confirmed, Some(trial)))
}

fn start(disk: &[&DevicePathNode], slot: Slot, trial: bool) -> Result {
    let partition = sibling_partition(disk, slot.bank())?;
    let path = device_path(partition)?;
    let mut storage = [MaybeUninit::uninit(); 1024];
    let mut builder = build::DevicePathBuilder::with_buf(&mut storage);
    for node in path.node_iter() {
        builder = builder.push(&node).map_err(|_| Status::BUFFER_TOO_SMALL)?;
    }
    let full_path = builder
        .push(&build::media::FilePath {
            path_name: cstr16!(r"\EFI\HATOS\KERNEL.EFI"),
        })
        .and_then(build::DevicePathBuilder::finalize)
        .map_err(|_| Status::BUFFER_TOO_SMALL)?;
    drop(path);
    let image = boot::load_image(
        boot::image_handle(),
        LoadImageSource::FromDevicePath {
            device_path: full_path,
            boot_policy: BootPolicy::ExactMatch,
        },
    )?;
    let options = slot.options(trial).as_slice_with_nul();
    {
        let mut child = boot::open_protocol_exclusive::<LoadedImage>(image)?;
        // SAFETY: The immutable options reside in static memory and their
        // exact byte size, including the terminator, is passed to EFI.
        #[allow(unsafe_code)]
        unsafe {
            child.set_load_options(
                options.as_ptr().cast(),
                u32::try_from(size_of_val(options)).unwrap(),
            );
        };
    }
    println!("HATOS UEFI: booting bank {slot:?}, trial={trial}");
    boot::start_image(image)
}

fn run() -> Result {
    let loader = boot::open_protocol_exclusive::<LoadedImage>(boot::image_handle())?;
    let selector = loader.device().ok_or(Status::NOT_FOUND)?;
    let selector_path = device_path(selector)?.to_boxed();
    let nodes: Vec<_> = selector_path.node_iter().collect();
    let (partition, disk) = nodes.split_last().ok_or(Status::UNSUPPORTED)?;
    if partition_number(partition) != Some(1) {
        return Err(Status::UNSUPPORTED.into());
    }
    let (confirmed, trial) = select(sibling_partition(disk, BOOT_ENV)?)?;
    if let Some(trial) = trial {
        let result = start(disk, trial, true);
        println!("HATOS UEFI: trial image returned {result:?}, selecting confirmed bank");
    }
    start(disk, confirmed, false)
}

#[entry]
fn main() -> Status {
    match run() {
        Ok(()) => Status::SUCCESS,
        Err(error) => {
            println!("HATOS UEFI: boot failed: {error:?}");
            error.status()
        }
    }
}
