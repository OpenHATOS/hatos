//! Host-testable UEFI Graphics Output Protocol (GOP) mode policy and selection.

/// Maximum horizontal or vertical resolution accepted for a GOP framebuffer.
pub const MAX_DIMENSION: u32 = 4096;

/// Policy governing whether and how the kernel changes the UEFI GOP mode before
/// `ExitBootServices`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModePolicy {
    /// Keep whatever mode firmware left active.
    Firmware,
    /// Select the largest supported XRGB8888 mode.
    Largest,
    /// Select the largest supported XRGB8888 mode within `[max_width, max_height]`.
    Max { max_width: u32, max_height: u32 },
    /// Select a supported XRGB8888 mode matching `(width, height)`.
    Exact { width: u32, height: u32 },
}

/// Geometry and pixel format of one UEFI GOP mode reported by `QueryMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeCandidate {
    pub index: u32,
    pub width: u32,
    pub height: u32,
    pub pixels_per_scanline: u32,
    pub format: u32,
    pub masks: [u32; 4],
}

/// Returns `true` if `candidate` is a supported 32-bit XRGB8888 linear mode.
#[must_use]
pub const fn is_supported_xrgb8888(candidate: ModeCandidate) -> bool {
    let xrgb8888 = candidate.format == 1
        || (candidate.format == 2
            && candidate.masks[0] == 0x00ff_0000
            && candidate.masks[1] == 0x0000_ff00
            && candidate.masks[2] == 0x0000_00ff
            && candidate.masks[3] == 0xff00_0000);
    if !xrgb8888
        || candidate.width == 0
        || candidate.width > MAX_DIMENSION
        || candidate.height == 0
        || candidate.height > MAX_DIMENSION
        || candidate.pixels_per_scanline < candidate.width
    {
        return false;
    }
    let Some(pitch) = candidate.pixels_per_scanline.checked_mul(4) else {
        return false;
    };
    pitch.checked_mul(candidate.height).is_some()
}

/// Parses `hatos.display-mode=` and `hatos.display-max=` from a kernel command line.
///
/// Later valid tokens override earlier ones. Malformed or out-of-range tokens
/// are ignored.
#[must_use]
pub fn parse_mode_policy(cmdline: &[u8], default: ModePolicy) -> ModePolicy {
    let mut policy = default;
    for token in cmdline.split(u8::is_ascii_whitespace) {
        if token.is_empty() {
            continue;
        }
        if let Some(value) = token.strip_prefix(b"hatos.display-mode=") {
            if value == b"firmware" || value == b"keep" {
                policy = ModePolicy::Firmware;
            } else if value == b"max" || value == b"native" {
                policy = ModePolicy::Largest;
            } else if let Some((width, height)) = parse_dimensions(value) {
                policy = ModePolicy::Exact { width, height };
            }
        } else if let Some(value) = token.strip_prefix(b"hatos.display-max=")
            && let Some((max_width, max_height)) = parse_dimensions(value)
        {
            policy = ModePolicy::Max {
                max_width,
                max_height,
            };
        }
    }
    policy
}

fn parse_dimensions(raw: &[u8]) -> Option<(u32, u32)> {
    let split = raw.iter().position(|byte| *byte == b'x')?;
    let width = parse_dimension(&raw[..split])?;
    let height = parse_dimension(&raw[split + 1..])?;
    Some((width, height))
}

fn parse_dimension(raw: &[u8]) -> Option<u32> {
    if raw.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for &byte in raw {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
    }
    (1..=MAX_DIMENSION).contains(&value).then_some(value)
}

/// Zero-allocation streaming selector over UEFI GOP modes.
#[derive(Debug, Clone, Copy)]
pub struct ModeSelector {
    policy: ModePolicy,
    best: Option<(u32, u32, u32)>,
}

impl ModeSelector {
    /// Creates a selector for `policy`.
    #[must_use]
    pub const fn new(policy: ModePolicy) -> Self {
        Self { policy, best: None }
    }

    /// Considers a single GOP mode candidate.
    pub fn consider(&mut self, candidate: ModeCandidate) {
        if !is_supported_xrgb8888(candidate) {
            return;
        }
        match self.policy {
            ModePolicy::Firmware => {}
            ModePolicy::Largest => self.update_largest(candidate),
            ModePolicy::Max {
                max_width,
                max_height,
            } => {
                if candidate.width <= max_width && candidate.height <= max_height {
                    self.update_largest(candidate);
                }
            }
            ModePolicy::Exact { width, height } => {
                if candidate.width == width && candidate.height == height && self.best.is_none() {
                    self.best = Some((candidate.index, candidate.width, candidate.height));
                }
            }
        }
    }

    fn update_largest(&mut self, candidate: ModeCandidate) {
        let area = u64::from(candidate.width) * u64::from(candidate.height);
        let replace = match self.best {
            None => true,
            Some((best_index, best_width, best_height)) => {
                let best_area = u64::from(best_width) * u64::from(best_height);
                area > best_area
                    || (area == best_area
                        && (candidate.width > best_width
                            || (candidate.width == best_width && candidate.index < best_index)))
            }
        };
        if replace {
            self.best = Some((candidate.index, candidate.width, candidate.height));
        }
    }

    /// Returns the chosen GOP mode index, if any.
    #[must_use]
    pub const fn finish(self) -> Option<u32> {
        match self.best {
            Some((index, _, _)) => Some(index),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(index: u32, width: u32, height: u32, format: u32) -> ModeCandidate {
        ModeCandidate {
            index,
            width,
            height,
            pixels_per_scanline: width,
            format,
            masks: [0; 4],
        }
    }

    #[test]
    fn parse_mode_policy_handles_defaults_and_overrides() {
        assert_eq!(
            parse_mode_policy(b"", ModePolicy::Largest),
            ModePolicy::Largest
        );
        assert_eq!(
            parse_mode_policy(b"hatos.display-mode=firmware", ModePolicy::Largest),
            ModePolicy::Firmware
        );
        assert_eq!(
            parse_mode_policy(b"hatos.display-mode=keep", ModePolicy::Largest),
            ModePolicy::Firmware
        );
        assert_eq!(
            parse_mode_policy(b"hatos.display-mode=native", ModePolicy::Firmware),
            ModePolicy::Largest
        );
        assert_eq!(
            parse_mode_policy(b"hatos.display-mode=max", ModePolicy::Firmware),
            ModePolicy::Largest
        );
        assert_eq!(
            parse_mode_policy(b"hatos.display-mode=1920x1080", ModePolicy::Firmware),
            ModePolicy::Exact {
                width: 1920,
                height: 1080,
            }
        );
        assert_eq!(
            parse_mode_policy(
                b"hatos.display-mode=1920x1080 hatos.display-max=1024x768",
                ModePolicy::Firmware,
            ),
            ModePolicy::Max {
                max_width: 1024,
                max_height: 768,
            }
        );
    }

    #[test]
    fn parse_mode_policy_ignores_malformed_tokens() {
        assert_eq!(
            parse_mode_policy(
                b"hatos.display-mode=0x600 hatos.display-mode=5000x1000 hatos.display-max=bad hatos.display-mode=800",
                ModePolicy::Largest,
            ),
            ModePolicy::Largest
        );
    }

    #[test]
    fn supported_xrgb8888_checks_format_masks_and_bounds() {
        assert!(is_supported_xrgb8888(candidate(0, 1920, 1080, 1)));
        assert!(!is_supported_xrgb8888(candidate(0, 1920, 1080, 0)));
        assert!(!is_supported_xrgb8888(candidate(0, 0, 1080, 1)));
        assert!(!is_supported_xrgb8888(candidate(0, 4097, 1080, 1)));
        assert!(!is_supported_xrgb8888(ModeCandidate {
            pixels_per_scanline: 600,
            ..candidate(0, 800, 600, 1)
        }));
        assert!(is_supported_xrgb8888(ModeCandidate {
            format: 2,
            masks: [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000],
            ..candidate(0, 800, 600, 2)
        }));
        assert!(!is_supported_xrgb8888(ModeCandidate {
            format: 2,
            masks: [0x0000_00ff, 0x0000_ff00, 0x00ff_0000, 0xff00_0000],
            ..candidate(0, 800, 600, 2)
        }));
    }

    #[test]
    fn selector_picks_largest_respecting_tie_breakers_and_filters() {
        let mut selector = ModeSelector::new(ModePolicy::Largest);
        selector.consider(candidate(0, 800, 600, 1));
        selector.consider(candidate(1, 3840, 2160, 0)); // unsupported RGBX
        selector.consider(candidate(2, 1080, 1920, 1));
        selector.consider(candidate(3, 1920, 1080, 1)); // same area, wider
        selector.consider(candidate(4, 1920, 1080, 1)); // same dims, higher index
        assert_eq!(selector.finish(), Some(3));
    }

    #[test]
    fn selector_handles_max_exact_and_firmware_policies() {
        let modes = [
            candidate(0, 800, 600, 1),
            candidate(1, 1024, 768, 1),
            candidate(2, 1280, 720, 1),
            candidate(3, 1920, 1080, 1),
        ];

        let mut capped = ModeSelector::new(ModePolicy::Max {
            max_width: 1024,
            max_height: 768,
        });
        let mut exact = ModeSelector::new(ModePolicy::Exact {
            width: 1280,
            height: 720,
        });
        let mut firmware = ModeSelector::new(ModePolicy::Firmware);

        for mode in modes {
            capped.consider(mode);
            exact.consider(mode);
            firmware.consider(mode);
        }

        assert_eq!(capped.finish(), Some(1));
        assert_eq!(exact.finish(), Some(2));
        assert_eq!(firmware.finish(), None);
    }
}
