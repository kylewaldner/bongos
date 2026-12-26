//! The screenshot tool, `attach_screenshot`.
//!
//! The window is drawn if it is dirty (or never drew) and captured from a foreground task, outside
//! the update the handler is called in, because drawing is not allowed inside event dispatch. The
//! capture is cropped to the region first, then scaled so its longest side fits the cap, and
//! answered as one in-memory PNG and one text item with the size. Nothing is written to disk, and
//! every buffer is dropped before the answer is returned.

use std::any::Any;
use std::io::Cursor;
use std::rc::Rc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bongos_attach_model::{AttachScreenshotInput, AttachScreenshotMeta, Region, fit_to_cap};
use bongos_mcp_model::{image_content, text_content};
use gpui::{App, AppContext as _, Task, Window};
use image::imageops::{self, FilterType};
use image::{ImageFormat, RgbaImage};
use serde_json::Value;

use crate::input::{arguments, resolve_window};
use crate::server::{AttachServer, ToolOutcome};

/// A captured frame. `_lease` is whatever the capture needs kept alive exactly as long as the
/// pixels, so a test can see when the frame is released.
pub struct Frame {
    pub image: RgbaImage,
    pub _lease: Box<dyn Any>,
}

impl Frame {
    pub fn new(image: RgbaImage) -> Self {
        Self {
            image,
            _lease: Box::new(()),
        }
    }
}

/// Where the pixels of a window come from.
pub trait WindowCapture {
    /// Captures the last drawn scene of `window`; the window has been drawn if it was dirty.
    fn capture(&self, window: &mut Window, cx: &mut App) -> Result<Frame, String>;
}

/// The capture of the platform window.
pub struct PlatformCapture;

impl WindowCapture for PlatformCapture {
    fn capture(&self, window: &mut Window, cx: &mut App) -> Result<Frame, String> {
        window
            .capture_image(cx)
            .map(Frame::new)
            .map_err(|error| error.to_string())
    }
}

/// The text of the answer in place of a picture while a native dialog is open.
pub fn native_dialog_notice(open: usize) -> String {
    format!(
        "a native dialog is open (path picker or platform prompt, {open} open); it is not drawn by bongos"
    )
}

/// Crops `image` (a capture of a window `logical` logical pixels across) to `region`, clamped to
/// the window, then scales it with a triangle filter so the longest side fits `max_side`. Returns
/// the picture and the image pixels per logical pixel.
pub fn crop_and_scale(
    image: RgbaImage,
    logical: (f32, f32),
    region: Option<&Region>,
    max_side: Option<u32>,
) -> Result<(RgbaImage, f32), String> {
    let (logical_width, logical_height) = logical;
    if !(logical_width > 0.0 && logical_height > 0.0) || image.width() == 0 || image.height() == 0 {
        return Err("the window has no size".to_string());
    }
    let (left, top, right, bottom) = match region {
        None => (0.0, 0.0, logical_width, logical_height),
        Some(region) => {
            let values = [region.x, region.y, region.width, region.height];
            if values.iter().any(|value| !value.is_finite()) {
                return Err("the region is not a finite rectangle".to_string());
            }
            (
                region.x.max(0.0),
                region.y.max(0.0),
                (region.x + region.width).min(logical_width),
                (region.y + region.height).min(logical_height),
            )
        }
    };
    if right <= left || bottom <= top {
        return Err("the region is empty after clamping it to the window".to_string());
    }
    let (per_x, per_y) = (
        image.width() as f32 / logical_width,
        image.height() as f32 / logical_height,
    );
    let first_x = ((left * per_x).floor() as u32).min(image.width() - 1);
    let first_y = ((top * per_y).floor() as u32).min(image.height() - 1);
    let end_x = ((right * per_x).ceil() as u32).min(image.width());
    let end_y = ((bottom * per_y).ceil() as u32).min(image.height());
    if end_x <= first_x || end_y <= first_y {
        return Err("the region is empty after clamping it to the window".to_string());
    }
    let (crop_width, crop_height) = (end_x - first_x, end_y - first_y);
    let cropped = if (crop_width, crop_height) == (image.width(), image.height()) {
        image
    } else {
        imageops::crop_imm(&image, first_x, first_y, crop_width, crop_height).to_image()
    };
    let (width, height) = fit_to_cap(crop_width, crop_height, max_side);
    let scaled = if (width, height) == (crop_width, crop_height) {
        cropped
    } else {
        imageops::resize(&cropped, width, height, FilterType::Triangle)
    };
    // The crop is snapped to whole pixels, so its logical span can differ from the region asked for.
    let scale = scaled.width() as f32 / (crop_width as f32 / per_x);
    Ok((scaled, scale))
}

fn encode_png(image: &RgbaImage) -> Result<String, String> {
    let mut bytes = Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, ImageFormat::Png)
        .map_err(|error| format!("cannot encode the screenshot: {error}"))?;
    Ok(STANDARD.encode(bytes.into_inner()))
}

/// The answer for `frame`; the frame and every buffer made from it are dropped before it returns.
fn answer(
    frame: Frame,
    window: u64,
    logical: (f32, f32),
    input: &AttachScreenshotInput,
) -> ToolOutcome {
    let (image, scale) =
        crop_and_scale(frame.image, logical, input.region.as_ref(), input.max_side)?;
    let meta = AttachScreenshotMeta {
        window,
        width: image.width(),
        height: image.height(),
        scale,
    };
    let data = encode_png(&image)?;
    let meta = serde_json::to_string(&meta).map_err(|error| error.to_string())?;
    Ok(vec![image_content(&data, "image/png"), text_content(&meta)])
}

/// `attach_screenshot { window?, region?, max_side? }`.
pub fn screenshot(input: Value, capture: Rc<dyn WindowCapture>, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachScreenshotInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    let open = cx.native_dialogs_open();
    if open > 0 {
        return Task::ready(Err(native_dialog_notice(open)));
    }
    let handle = match resolve_window(input.window, cx) {
        Ok(handle) => handle,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.spawn(async move |cx| {
        let captured = cx
            .update_window(handle, |_, window, cx| {
                window.draw_if_dirty(cx);
                let frame = capture
                    .capture(window, cx)
                    .map_err(|error| format!("cannot capture the window: {error}"))?;
                let size = window.viewport_size();
                Ok::<_, String>((frame, (f32::from(size.width), f32::from(size.height))))
            })
            .map_err(|_| crate::input::WINDOW_NOT_FOUND.to_string())??;
        let (frame, logical) = captured;
        answer(frame, handle.window_id().as_u64(), logical, &input)
    })
}

/// Registers the screenshot handler, capturing the platform windows, on `server`.
pub fn register(server: &mut AttachServer) {
    register_with(server, Rc::new(PlatformCapture));
}

/// Registers the screenshot handler on `server`, taking pixels from `capture`.
pub fn register_with(server: &mut AttachServer, capture: Rc<dyn WindowCapture>) {
    server.register_handler("attach_screenshot", move |input, cx| {
        screenshot(input, capture.clone(), cx)
    });
}

#[cfg(test)]
#[path = "screenshot_tests.rs"]
pub(crate) mod tests;
