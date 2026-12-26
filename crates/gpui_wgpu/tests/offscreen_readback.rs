//! Renders scenes with an offscreen `WgpuRenderer` (no window, no surface) and
//! checks the pixels read back by `render_scene_to_image`.
//!
//! This binary has its own `main` (`harness = false`) so that it can point the
//! Vulkan loader at lavapipe, the software driver, before any thread or wgpu
//! instance exists. It answers the `--list` query of the test runner with one
//! test, `offscreen_readback`, and runs every check in that one test. When no
//! adapter can be created at all it prints why and passes.

use gpui::{Bounds, ContentMask, DevicePixels, Hsla, Point, Quad, ScaledPixels, Scene, Size, rgb};
use gpui_wgpu::{WgpuContext, WgpuRenderer, wgpu};
use std::path::{Path, PathBuf};

const TEST_NAME: &str = "offscreen_readback";

const BLACK: [u8; 4] = [0, 0, 0, 255];
const RED: u32 = 0xff0000;
const GREEN: u32 = 0x00ff00;
const BLUE: u32 = 0x0000ff;
const WHITE: u32 = 0xffffff;

/// Largest difference allowed per channel, for the round trip of a color
/// through floating point conversions in the shaders.
const TOLERANCE: u8 = 2;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--list") {
        if !args.iter().any(|arg| arg == "--ignored") {
            println!("{TEST_NAME}: test");
        }
        return;
    }

    use_lavapipe_when_no_driver_is_chosen();

    let context = match WgpuContext::new_offscreen() {
        Ok(context) => context,
        Err(error) => {
            println!("{TEST_NAME}: skipped, no GPU adapter could be created: {error:#}");
            return;
        }
    };
    let info = context.adapter.get_info();
    println!(
        "{TEST_NAME}: rendering on {} ({:?}, {:?})",
        info.name, info.backend, info.device_type
    );

    known_quads_read_back_as_drawn(&context);
    odd_widths_strip_row_padding(&context);
    bgra_and_rgba_formats_give_the_same_image(&context);
    present_without_surface_returns_quietly(&context);

    println!("{TEST_NAME}: 4 checks passed");
}

/// Points the Vulkan loader at lavapipe unless the environment already chose
/// a driver, so the test renders the same way on every machine.
fn use_lavapipe_when_no_driver_is_chosen() {
    if std::env::var_os("VK_ICD_FILENAMES").is_some() {
        return;
    }
    let Some(icd) = find_lavapipe_icd() else {
        println!("{TEST_NAME}: no lavapipe ICD found; using the default Vulkan driver");
        return;
    };
    // SAFETY: this runs at the start of `main`, before any other thread exists,
    // so nothing can read the environment concurrently.
    unsafe {
        std::env::set_var("VK_ICD_FILENAMES", &icd);
        std::env::set_var("VK_DRIVER_FILES", &icd);
        std::env::set_var("ZED_ALLOW_EMULATED_GPU", "1");
    }
}

/// The lavapipe ICD manifest: `lvp_icd.<arch>.json`, then `lvp_icd.json`, then
/// any other `lvp_icd*.json` that is not for 32-bit x86, first in
/// `/usr/share/vulkan/icd.d`, then in `/etc/vulkan/icd.d`.
fn find_lavapipe_icd() -> Option<PathBuf> {
    let arch = std::env::consts::ARCH;
    for dir in ["/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d"] {
        let dir = Path::new(dir);
        for name in [format!("lvp_icd.{arch}.json"), "lvp_icd.json".to_string()] {
            let path = dir.join(name);
            if path.is_file() {
                return Some(path);
            }
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut candidates: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                name.starts_with("lvp_icd")
                    && name.ends_with(".json")
                    && !name.contains("i686")
                    && !name.contains("i386")
                    && path.is_file()
            })
            .collect();
        candidates.sort();
        if let Some(path) = candidates.into_iter().next() {
            return Some(path);
        }
    }
    None
}

/// A solid rectangle in device pixels.
#[derive(Clone, Copy)]
struct Rect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    color: u32,
}

impl Rect {
    fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

fn rgba_of(color: u32) -> [u8; 4] {
    [(color >> 16) as u8, (color >> 8) as u8, color as u8, 255]
}

fn scaled_bounds(x: u32, y: u32, width: u32, height: u32) -> Bounds<ScaledPixels> {
    Bounds {
        origin: Point {
            x: ScaledPixels(x as f32),
            y: ScaledPixels(y as f32),
        },
        size: Size {
            width: ScaledPixels(width as f32),
            height: ScaledPixels(height as f32),
        },
    }
}

/// A scene of non-overlapping solid quads on a `width` x `height` viewport.
fn scene_of(rects: &[Rect], width: u32, height: u32) -> Scene {
    let viewport = scaled_bounds(0, 0, width, height);
    let mut scene = Scene::default();
    for rect in rects {
        scene.insert_primitive(Quad {
            bounds: scaled_bounds(rect.x, rect.y, rect.width, rect.height),
            content_mask: ContentMask { bounds: viewport },
            background: Hsla::from(rgb(rect.color)).into(),
            ..Default::default()
        });
    }
    scene.finish();
    scene
}

fn offscreen_renderer(
    context: &WgpuContext,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> WgpuRenderer {
    WgpuRenderer::new_offscreen(
        context,
        Size {
            width: DevicePixels(width as i32),
            height: DevicePixels(height as i32),
        },
        format,
    )
    .expect("create offscreen renderer")
}

/// Asserts that every pixel of `image` is the color of the topmost rect that
/// covers it, or the opaque black background where none does.
fn assert_image_shows(
    image: &image::RgbaImage,
    rects: &[Rect],
    width: u32,
    height: u32,
    label: &str,
) {
    assert_eq!(
        image.dimensions(),
        (width, height),
        "{label}: image size in device pixels"
    );
    for y in 0..height {
        for x in 0..width {
            let expected = rects
                .iter()
                .rev()
                .find(|rect| rect.contains(x, y))
                .map_or(BLACK, |rect| rgba_of(rect.color));
            let actual = image.get_pixel(x, y).0;
            let close = actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= TOLERANCE);
            assert!(
                close,
                "{label}: pixel ({x}, {y}) is {actual:?}, expected {expected:?}"
            );
        }
    }
}

fn known_quads_read_back_as_drawn(context: &WgpuContext) {
    let (width, height) = (64, 48);
    let rects = [
        Rect {
            x: 4,
            y: 4,
            width: 20,
            height: 12,
            color: RED,
        },
        Rect {
            x: 30,
            y: 6,
            width: 16,
            height: 16,
            color: GREEN,
        },
        Rect {
            x: 8,
            y: 26,
            width: 40,
            height: 10,
            color: BLUE,
        },
        Rect {
            x: 50,
            y: 30,
            width: 10,
            height: 14,
            color: WHITE,
        },
    ];
    let mut renderer = offscreen_renderer(context, width, height, wgpu::TextureFormat::Bgra8Unorm);
    let image = renderer
        .render_scene_to_image(&scene_of(&rects, width, height))
        .expect("render known quads");

    // A few sample points by hand, then every pixel.
    assert_eq!(image.get_pixel(10, 10).0[..3], [255, 0, 0], "inside red");
    assert_eq!(image.get_pixel(38, 14).0[..3], [0, 255, 0], "inside green");
    assert_eq!(image.get_pixel(20, 30).0[..3], [0, 0, 255], "inside blue");
    assert_eq!(
        image.get_pixel(55, 40).0[..3],
        [255, 255, 255],
        "inside white"
    );
    assert_eq!(image.get_pixel(0, 0).0, BLACK, "background corner");
    assert_eq!(image.get_pixel(27, 20).0, BLACK, "background between quads");
    assert_image_shows(&image, &rects, width, height, "known quads");
    println!("{TEST_NAME}: known quads read back as drawn");
}

/// One row-high quad per row, with a start and length that differ from row to
/// row, so a row read with the wrong stride shows up as a shifted staircase.
fn staircase(width: u32, height: u32) -> Vec<Rect> {
    let colors = [RED, GREEN, BLUE, WHITE];
    (0..height)
        .map(|y| {
            let x = ((y * 3) % 5).min(width - 1);
            Rect {
                x,
                y,
                width: ((y * 7) % (width - x)) + 1,
                height: 1,
                color: colors[y as usize % colors.len()],
            }
        })
        .collect()
}

fn odd_widths_strip_row_padding(context: &WgpuContext) {
    // 37 * 4 = 148 and 70 * 4 = 280 bytes per row need padding to 256 and 512;
    // 64 * 4 = 256 needs none.
    for (width, height) in [(37, 23), (70, 9), (64, 5), (1, 3)] {
        let rects = staircase(width, height);
        let mut renderer =
            offscreen_renderer(context, width, height, wgpu::TextureFormat::Bgra8Unorm);
        let image = renderer
            .render_scene_to_image(&scene_of(&rects, width, height))
            .expect("render staircase");
        assert_image_shows(
            &image,
            &rects,
            width,
            height,
            &format!("{width}x{height} staircase"),
        );
    }
    println!("{TEST_NAME}: odd widths strip row padding");
}

fn bgra_and_rgba_formats_give_the_same_image(context: &WgpuContext) {
    let (width, height) = (37, 23);
    let rects = [
        Rect {
            x: 0,
            y: 0,
            width: 10,
            height: 23,
            color: RED,
        },
        Rect {
            x: 12,
            y: 2,
            width: 9,
            height: 9,
            color: BLUE,
        },
        Rect {
            x: 24,
            y: 12,
            width: 13,
            height: 11,
            color: GREEN,
        },
        Rect {
            x: 13,
            y: 15,
            width: 6,
            height: 6,
            color: WHITE,
        },
    ];
    let scene = scene_of(&rects, width, height);

    let bgra = offscreen_renderer(context, width, height, wgpu::TextureFormat::Bgra8Unorm)
        .render_scene_to_image(&scene)
        .expect("render Bgra8Unorm");
    let rgba = offscreen_renderer(context, width, height, wgpu::TextureFormat::Rgba8Unorm)
        .render_scene_to_image(&scene)
        .expect("render Rgba8Unorm");

    assert_image_shows(&bgra, &rects, width, height, "Bgra8Unorm");
    assert_image_shows(&rgba, &rects, width, height, "Rgba8Unorm");
    assert!(
        bgra.as_raw() == rgba.as_raw(),
        "Bgra8Unorm and Rgba8Unorm read back different images"
    );
    println!("{TEST_NAME}: Bgra8Unorm and Rgba8Unorm give the same image");
}

fn present_without_surface_returns_quietly(context: &WgpuContext) {
    let (width, height) = (20, 10);
    let rects = [Rect {
        x: 2,
        y: 2,
        width: 6,
        height: 6,
        color: GREEN,
    }];
    let scene = scene_of(&rects, width, height);
    let mut renderer = offscreen_renderer(context, width, height, wgpu::TextureFormat::Bgra8Unorm);

    assert!(
        !renderer.draw(&scene),
        "an offscreen renderer has no surface to present to"
    );
    // The present path left the renderer usable.
    let image = renderer
        .render_scene_to_image(&scene)
        .expect("render after the present path");
    assert_image_shows(&image, &rects, width, height, "after draw");

    // Resizing touches no surface either, and the capture follows the new size.
    let (width, height) = (33, 17);
    renderer.update_drawable_size(Size {
        width: DevicePixels(width as i32),
        height: DevicePixels(height as i32),
    });
    let rects = [Rect {
        x: 20,
        y: 5,
        width: 10,
        height: 9,
        color: RED,
    }];
    assert!(!renderer.draw(&scene_of(&rects, width, height)));
    let image = renderer
        .render_scene_to_image(&scene_of(&rects, width, height))
        .expect("render after resize");
    assert_image_shows(&image, &rects, width, height, "after resize");
    println!("{TEST_NAME}: the present path without a surface returns quietly");
}
