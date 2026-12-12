use std::{borrow::Cow, sync::Once};

use iced_core::{Color, Font, Pixels, Rectangle, Size};
use iced_graphics::{Viewport, damage};
use iced_tiny_skia::Layer;
// Enables a softbuffer backend without selecting the system Wayland client.
use softbuffer as _;

pub const WIDTH: u32 = 1024;
pub const HEIGHT: u32 = 768;
pub const SANS: Font = Font::with_name("DejaVu Sans");
pub const MONO: Font = Font::with_name("Liberation Mono");
pub type Renderer = iced_tiny_skia::Renderer;
pub type Element<'a, M> = iced_core::Element<'a, M, iced_core::Theme, Renderer>;

/// Load the bundled fonts once for all software surfaces.
///
/// # Panics
/// Panics if a previous font update poisoned the font system lock.
pub fn load_fonts() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut fonts = iced_graphics::text::font_system()
            .write()
            .expect("font system lock");
        fonts.load_font(Cow::Borrowed(include_bytes!("../assets/DejaVuSans.ttf")));
        fonts.load_font(Cow::Borrowed(include_bytes!(
            "../assets/LiberationMono-Regular.ttf"
        )));
    });
}

#[must_use]
pub fn rgb565([r, g, b, _]: [u8; 4]) -> u16 {
    (u16::from(r) >> 3) << 11 | (u16::from(g) >> 2) << 5 | (u16::from(b) >> 3)
}

pub struct Surface {
    renderer: Renderer,
    viewport: Viewport,
    clip_mask: tiny_skia::Mask,
    rgba: Vec<u32>,
    rgb565: Vec<u16>,
    last: Option<Vec<Layer>>,
    last_background: Color,
}

impl Default for Surface {
    fn default() -> Self {
        Self::new()
    }
}

impl Surface {
    /// Create a software surface at the HATOS logical resolution.
    ///
    /// # Panics
    /// Panics if the fixed display dimensions are invalid.
    #[must_use]
    pub fn new() -> Self {
        load_fonts();
        Self {
            renderer: Renderer::new(SANS, Pixels(16.0)),
            viewport: Viewport::with_physical_size(Size::new(WIDTH, HEIGHT), 1.0),
            clip_mask: tiny_skia::Mask::new(WIDTH, HEIGHT).expect("valid display dimensions"),
            rgba: vec![0; (WIDTH * HEIGHT) as usize],
            rgb565: vec![0; (WIDTH * HEIGHT) as usize],
            last: None,
            last_background: Color::TRANSPARENT,
        }
    }
    pub fn renderer(&mut self) -> &mut Renderer {
        &mut self.renderer
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    /// Draw damaged regions and update the RGB565 pixels.
    ///
    /// # Panics
    /// Panics if the surface buffer no longer matches its fixed dimensions.
    pub fn present(&mut self, background: Color) -> Vec<hatos_graphics::Rect> {
        let bounds = Rectangle::with_size(self.viewport.logical_size());
        let regions = self
            .last
            .as_ref()
            .filter(|_| self.last_background == background)
            .map_or_else(
                || vec![bounds],
                |last| {
                    damage::diff(
                        last,
                        self.renderer.layers(),
                        |layer| vec![layer.bounds],
                        Layer::damage,
                    )
                },
            );
        // Group only after rounding: a subpixel intersection can cover a real pixel.
        let regions = regions
            .into_iter()
            .filter_map(|r| r.intersection(&bounds))
            .map(|r| {
                let x = r.x.floor();
                let y = r.y.floor();
                Rectangle {
                    x,
                    y,
                    width: (r.x + r.width).ceil() - x,
                    height: (r.y + r.height).ceil() - y,
                }
            })
            .collect();
        let regions = damage::group(regions, bounds);
        let rects: Vec<_> = regions
            .iter()
            .map(|r| {
                let x = r.x.floor().max(0.0) as usize;
                let y = r.y.floor().max(0.0) as usize;
                let right = (r.x + r.width).ceil().min(WIDTH as f32) as usize;
                let bottom = (r.y + r.height).ceil().min(HEIGHT as f32) as usize;
                hatos_graphics::Rect {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                }
            })
            .collect();
        if !rects.is_empty() {
            let damage: Vec<_> = rects
                .iter()
                .map(|r| Rectangle {
                    x: r.x as f32,
                    y: r.y as f32,
                    width: r.width as f32,
                    height: r.height as f32,
                })
                .collect();
            let mut pixmap = tiny_skia::PixmapMut::from_bytes(
                bytemuck::cast_slice_mut(&mut self.rgba),
                WIDTH,
                HEIGHT,
            )
            .expect("valid pixel buffer");
            self.renderer.draw(
                &mut pixmap,
                &mut self.clip_mask,
                &self.viewport,
                &damage,
                background,
            );
            let bytes: &[u8] = bytemuck::cast_slice(&self.rgba);
            for r in &rects {
                for y in r.y..r.y + r.height {
                    for x in r.x..r.x + r.width {
                        let index = y * WIDTH as usize + x;
                        let pixel = &bytes[index * 4..index * 4 + 4];
                        // Iced swaps red and blue for its softbuffer-oriented pixmap.
                        self.rgb565[index] = rgb565([pixel[2], pixel[1], pixel[0], pixel[3]]);
                    }
                }
            }
        }
        self.last = Some(self.renderer.layers().to_vec());
        self.last_background = background;
        rects
    }
    #[must_use]
    pub fn rgb565_pixels(&self) -> &[u16] {
        &self.rgb565
    }
}
#[cfg(test)]
#[allow(clippy::cast_precision_loss)] // Fixed display coordinates fit exactly in f32.
mod tests {
    use super::*;
    use iced_core::{Color, Length, Size, mouse, renderer};
    use iced_runtime::{UserInterface, user_interface::Cache};
    use iced_widget::{container, text};

    const BG: Color = Color::from_rgb8(0x10, 0x19, 0x22);
    fn draw(surface: &mut Surface, label: &str, cache: Cache) -> Cache {
        let element = container(text(label)).style(|_| container::Style::default().background(BG));
        let mut ui = UserInterface::<(), _, _>::build(
            element,
            Size::new(WIDTH as f32, HEIGHT as f32),
            cache,
            surface.renderer(),
        );
        ui.draw(
            surface.renderer(),
            &iced_core::Theme::Dark,
            &renderer::Style::default(),
            mouse::Cursor::Unavailable,
        );
        ui.into_cache()
    }
    fn text_bounds(surface: &mut Surface, label: &str) -> Rectangle {
        let mut element: Element<'_, ()> = container(text(label)).into();
        let mut tree = iced_core::widget::Tree::new(element.as_widget());
        let limits =
            iced_core::layout::Limits::new(Size::ZERO, Size::new(WIDTH as f32, HEIGHT as f32));
        element
            .as_widget_mut()
            .layout(&mut tree, surface.renderer(), &limits)
            .children()[0]
            .bounds()
    }
    #[test]
    fn rgb565_packs_known_colours() {
        assert_eq!(rgb565([0x76, 0xe4, 0xc0, 0xff]), 0x7738);
        assert_eq!(rgb565([0x10, 0x19, 0x22, 0xff]), 0x10c4);
        assert_eq!(rgb565([0, 0, 0, 0xff]), 0);
        assert_eq!(rgb565([0xff, 0xff, 0xff, 0xff]), 0xffff);
    }
    #[test]
    fn first_frame_damages_whole_screen() {
        let mut surface = Surface::new();
        let _cache = draw(&mut surface, "HATOS", Cache::default());
        assert_eq!(surface.present(BG), vec![hatos_graphics::Rect::FULL]);
        assert!(surface.rgb565_pixels().iter().any(|&p| p != 0x10c4));
    }
    #[test]
    fn identical_frames_report_no_damage() {
        let mut surface = Surface::new();
        let cache = draw(&mut surface, "HATOS", Cache::default());
        surface.present(BG);
        let _cache = draw(&mut surface, "HATOS", cache);
        assert_eq!(surface.present(BG), vec![]);
    }
    #[test]
    fn changed_text_damages_only_its_region() {
        let mut surface = Surface::new();
        let bounds = text_bounds(&mut surface, "HATOS").union(&text_bounds(&mut surface, "HELLO"));
        let cache = draw(&mut surface, "HATOS", Cache::default());
        surface.present(BG);
        let _cache = draw(&mut surface, "HELLO", cache);
        let damage = surface.present(BG);
        assert_ne!(damage, vec![]);
        assert!(
            damage
                .iter()
                .all(|r| (r.x + r.width) as f32 <= bounds.x + bounds.width + 2.0
                    && (r.y + r.height) as f32 <= bounds.y + bounds.height + 2.0)
        );
    }
    #[test]
    fn background_change_damages_whole_screen() {
        let mut surface = Surface::new();
        let cache = draw(&mut surface, "HATOS", Cache::default());
        surface.present(BG);
        let _cache = draw(&mut surface, "HATOS", cache);
        assert_eq!(
            surface.present(Color::BLACK),
            vec![hatos_graphics::Rect::FULL]
        );
    }
    #[test]
    fn fractional_edge_quad_damages_last_column() {
        use iced_core::Renderer as _;
        let mut surface = Surface::new();
        let bounds = Rectangle {
            x: 1023.25,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        };
        let draw_quad = |surface: &mut Surface, color| {
            let renderer = surface.renderer();
            renderer.reset(Rectangle::with_size(Size::new(WIDTH as f32, HEIGHT as f32)));
            renderer.start_layer(bounds);
            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    ..renderer::Quad::default()
                },
                color,
            );
            renderer.end_layer();
        };
        draw_quad(&mut surface, Color::WHITE);
        surface.present(BG);
        let before = surface.rgb565_pixels()[1023];
        draw_quad(&mut surface, Color::from_rgb8(255, 0, 0));
        assert_eq!(
            surface.present(BG),
            vec![hatos_graphics::Rect {
                x: 1023,
                y: 0,
                width: 1,
                height: 10
            }]
        );
        assert_ne!(surface.rgb565_pixels()[1023], before);
    }
    #[test]
    fn mint_quad_reaches_rgb565_buffer() {
        let mut surface = Surface::new();
        let element = container(iced_widget::Space::new())
            .width(Length::Fixed(10.0))
            .height(Length::Fixed(10.0))
            .style(|_| container::Style::default().background(Color::from_rgb8(0x76, 0xe4, 0xc0)));
        let mut ui = UserInterface::<(), _, _>::build(
            element,
            Size::new(WIDTH as f32, HEIGHT as f32),
            Cache::default(),
            surface.renderer(),
        );
        ui.draw(
            surface.renderer(),
            &iced_core::Theme::Dark,
            &renderer::Style::default(),
            mouse::Cursor::Unavailable,
        );
        surface.present(BG);
        assert_eq!(surface.rgb565_pixels()[0], 0x7738);
    }
}
