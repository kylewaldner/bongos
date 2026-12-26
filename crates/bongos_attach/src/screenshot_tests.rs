//! The screenshot tool against a fake capture, so no GPU is needed.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use bongos_attach_model::redact_for_log;
use gpui::{
    Context, IntoElement, ParentElement as _, PathPromptOptions, Render, TestAppContext, Window,
    div,
};
use image::Rgba;
use serde_json::{Value, json};

use super::*;
use crate::server::tests::{
    Client, Env, OWN, names, off_thread, run_dir, short_temp, test_options,
};

/// Counts the frames dropped.
struct DropCount(Rc<Cell<usize>>);

impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

/// A capture that answers an image of `size` (or the error), and keeps count.
struct FakeCapture {
    answer: RefCell<Result<(u32, u32), String>>,
    calls: Cell<usize>,
    draws_seen: Cell<Option<u64>>,
    frames_dropped: Rc<Cell<usize>>,
}

impl FakeCapture {
    fn new(answer: Result<(u32, u32), String>) -> Rc<Self> {
        Rc::new(Self {
            answer: RefCell::new(answer),
            calls: Cell::new(0),
            draws_seen: Cell::new(None),
            frames_dropped: Rc::new(Cell::new(0)),
        })
    }
}

impl WindowCapture for FakeCapture {
    fn capture(&self, window: &mut Window, _: &mut App) -> Result<Frame, String> {
        self.calls.set(self.calls.get() + 1);
        self.draws_seen.set(Some(window.draw_count()));
        let (width, height) = self.answer.borrow().clone()?;
        Ok(Frame {
            image: RgbaImage::new(width, height),
            _lease: Box::new(DropCount(self.frames_dropped.clone())),
        })
    }
}

struct Blank;

impl Render for Blank {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child("blank")
    }
}

/// An image whose pixel at (x, y) is `[x, y, 0, 255]`.
fn gradient(width: u32, height: u32) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| Rgba([x as u8, y as u8, 0, 255]))
}

fn region(x: f32, y: f32, width: f32, height: f32) -> Region {
    Region {
        x,
        y,
        width,
        height,
    }
}

fn meta(outcome: &ToolOutcome) -> AttachScreenshotMeta {
    let items = outcome.as_ref().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["type"], "image");
    assert_eq!(items[0]["mimeType"], "image/png");
    assert_eq!(items[1]["type"], "text");
    serde_json::from_str(items[1]["text"].as_str().unwrap()).unwrap()
}

async fn shoot(
    cx: &mut TestAppContext,
    capture: &Rc<FakeCapture>,
    window: u64,
    extra: Value,
) -> ToolOutcome {
    let mut input = json!({ "window": window });
    input
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let capture: Rc<dyn WindowCapture> = capture.clone();
    cx.update(|cx| screenshot(input, capture, cx)).await
}

#[test]
fn region_is_clamped_to_the_window_before_cropping() {
    let (cropped, scale) = crop_and_scale(
        gradient(100, 50),
        (100.0, 50.0),
        Some(&region(20.0, 10.0, 1000.0, 1000.0)),
        None,
    )
    .unwrap();
    assert_eq!((cropped.width(), cropped.height()), (80, 40));
    assert_eq!(cropped.get_pixel(0, 0), &Rgba([20, 10, 0, 255]));
    assert_eq!(scale, 1.0);

    let (cropped, _) = crop_and_scale(
        gradient(100, 50),
        (100.0, 50.0),
        Some(&region(-10.0, -10.0, 60.0, 35.0)),
        None,
    )
    .unwrap();
    assert_eq!((cropped.width(), cropped.height()), (50, 25));
    assert_eq!(cropped.get_pixel(0, 0), &Rgba([0, 0, 0, 255]));
}

#[test]
fn a_fractional_region_reports_the_scale_of_the_pixels_it_cropped() {
    let (cropped, scale) = crop_and_scale(
        gradient(100, 50),
        (100.0, 50.0),
        Some(&region(0.3, 0.0, 10.0, 10.0)),
        None,
    )
    .unwrap();
    assert_eq!(cropped.width(), 11);
    assert_eq!(scale, 1.0);
}

#[test]
fn a_region_is_in_logical_pixels_of_a_scaled_capture() {
    let (cropped, scale) = crop_and_scale(
        gradient(200, 100),
        (100.0, 50.0),
        Some(&region(10.0, 5.0, 20.0, 10.0)),
        None,
    )
    .unwrap();
    assert_eq!((cropped.width(), cropped.height()), (40, 20));
    assert_eq!(cropped.get_pixel(0, 0), &Rgba([20, 10, 0, 255]));
    assert_eq!(scale, 2.0);
}

#[test]
fn an_empty_region_after_clamping_is_an_error() {
    for empty in [
        region(100.0, 0.0, 10.0, 10.0),
        region(-20.0, 0.0, 10.0, 10.0),
        region(0.0, 0.0, 0.0, 10.0),
        region(0.0, 0.0, 10.0, -5.0),
        region(f32::NAN, 0.0, 10.0, 10.0),
    ] {
        let error = crop_and_scale(gradient(100, 50), (100.0, 50.0), Some(&empty), None)
            .expect_err("an empty region");
        assert!(error.contains("region"), "{error}");
    }
}

#[test]
fn a_3000_by_2000_image_scales_to_1568_by_1045() {
    let (scaled, scale) =
        crop_and_scale(RgbaImage::new(3000, 2000), (3000.0, 2000.0), None, None).unwrap();
    assert_eq!((scaled.width(), scaled.height()), (1568, 1045));
    assert!((scale - 1568.0 / 3000.0).abs() < 1e-6, "{scale}");

    let (small, scale) =
        crop_and_scale(RgbaImage::new(800, 600), (800.0, 600.0), None, None).unwrap();
    assert_eq!((small.width(), small.height()), (800, 600));
    assert_eq!(scale, 1.0);
}

#[test]
fn max_side_is_clamped_to_the_allowed_range() {
    let long_edge = |max_side| {
        let (scaled, _) = crop_and_scale(
            RgbaImage::new(3000, 2000),
            (3000.0, 2000.0),
            None,
            Some(max_side),
        )
        .unwrap();
        scaled.width()
    };
    assert_eq!(long_edge(10), 256);
    assert_eq!(long_edge(5000), 2576);
    assert_eq!(long_edge(1000), 1000);
}

#[gpui::test]
async fn the_answer_is_a_png_and_the_size_and_the_frame_is_dropped(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| Blank);
    cx.run_until_parked();
    let id = window.window_id().as_u64();
    let capture = FakeCapture::new(Ok((3000, 2000)));
    let outcome = shoot(cx, &capture, id, json!({})).await;
    let shot = meta(&outcome);
    assert_eq!((shot.window, shot.width, shot.height), (id, 1568, 1045));

    let data = outcome.as_ref().unwrap()[0]["data"].as_str().unwrap();
    let bytes = STANDARD.decode(data).unwrap();
    let decoded = image::load_from_memory_with_format(&bytes, ImageFormat::Png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (1568, 1045));
    assert_eq!(capture.calls.get(), 1);
    assert_eq!(capture.frames_dropped.get(), 1);
}

#[gpui::test]
async fn no_frame_outlives_a_failed_answer(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| Blank);
    cx.run_until_parked();
    let capture = FakeCapture::new(Ok((100, 100)));
    let outcome = shoot(
        cx,
        &capture,
        window.window_id().as_u64(),
        json!({ "region": { "x": 50000.0, "y": 50000.0, "width": 10.0, "height": 10.0 } }),
    )
    .await;
    assert!(outcome.unwrap_err().contains("region"));
    assert_eq!(capture.frames_dropped.get(), 1);
}

#[gpui::test]
async fn a_dirty_window_is_drawn_then_captured(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| Blank);
    cx.run_until_parked();
    let drawn_before = window
        .update(cx, |_, window, _| {
            window.refresh();
            window.draw_count()
        })
        .unwrap();
    let capture = FakeCapture::new(Ok((64, 64)));
    let outcome = shoot(cx, &capture, window.window_id().as_u64(), json!({})).await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert!(capture.draws_seen.get().unwrap() > drawn_before);
}

#[gpui::test]
async fn a_capture_error_is_a_tool_error_and_is_not_retried(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| Blank);
    cx.run_until_parked();
    let capture = FakeCapture::new(Err("device lost".to_string()));
    let outcome = shoot(cx, &capture, window.window_id().as_u64(), json!({})).await;
    let error = outcome.unwrap_err();
    assert!(error.contains("device lost"), "{error}");
    assert_eq!(capture.calls.get(), 1);

    *capture.answer.borrow_mut() = Ok((64, 64));
    let outcome = shoot(cx, &capture, window.window_id().as_u64(), json!({})).await;
    assert!(outcome.is_ok());
    assert_eq!(capture.calls.get(), 2);
}

#[gpui::test]
async fn an_open_native_dialog_answers_a_notice_and_captures_nothing(cx: &mut TestAppContext) {
    let window = cx.add_window(|_, _| Blank);
    cx.run_until_parked();
    let _prompt = cx.update(|cx| {
        cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        })
    });
    let capture = FakeCapture::new(Ok((64, 64)));
    let outcome = shoot(cx, &capture, window.window_id().as_u64(), json!({})).await;
    let error = outcome.unwrap_err();
    assert!(error.contains("a native dialog is open"), "{error}");
    assert!(error.contains("it is not drawn by bongos"), "{error}");
    assert_eq!(capture.calls.get(), 0);
}

#[gpui::test]
async fn a_window_that_is_not_open_is_not_found(cx: &mut TestAppContext) {
    let capture = FakeCapture::new(Ok((64, 64)));
    let outcome = shoot(cx, &capture, 987_654_321, json!({})).await;
    assert_eq!(outcome.unwrap_err(), crate::input::WINDOW_NOT_FOUND);
    assert_eq!(capture.calls.get(), 0);
}

#[test]
fn the_log_keeps_the_window_and_the_size_only() {
    let image = image_content("QUJD", "image/png");
    let text = text_content(r#"{"window":7,"width":10,"height":5,"scale":2.0}"#);
    let logged = redact_for_log("attach_screenshot", &Value::Array(vec![image, text]));
    assert_eq!(logged, json!({ "window": 7, "width": 10, "height": 5 }));
}

fn source_of_this_module() -> &'static str {
    include_str!("screenshot.rs")
}

#[test]
fn the_tool_uses_no_file_apis() {
    let source = source_of_this_module();
    let production = source.split("#[cfg(test)]").next().unwrap();
    for needle in [
        "std::fs",
        "tempfile",
        "File::",
        "temp_dir",
        "data_dir",
        "create_dir",
    ] {
        assert!(!production.contains(needle), "screenshot.rs uses {needle}");
    }
}

#[gpui::test]
async fn served_calls_are_logged_without_data_and_write_no_file(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let (queued, queue) = smol::channel::unbounded();
    let env = Env::start_with(cx, test_options(&base, OWN), Some(queued));
    let capture = FakeCapture::new(Ok((3000, 2000)));
    env.server
        .update(cx, |server, _| register_with(server, capture.clone()));
    let window = cx.add_window(|_, _| Blank);
    cx.run_until_parked();
    let id = window.window_id().as_u64();
    let (socket, token) = (env.socket(cx), env.token(cx));
    let before: Vec<Vec<String>> = vec![names(&run_dir(&base)), names(&base.join("data"))];

    let client = off_thread(move || {
        let mut client = Client::connect(&socket, &token).unwrap();
        client.initialize();
        client.send_call(1, "attach_screenshot", json!({ "window": id }));
        client
    })
    .await;
    queue.recv().await.unwrap();
    let answer = off_thread(move || {
        let mut client = client;
        client.receive().unwrap()
    })
    .await;
    assert_eq!(answer["result"]["content"][0]["type"], "image", "{answer}");

    let entries = env.log_entries(cx);
    let entry = entries
        .iter()
        .find(|entry| entry.tool.as_deref() == Some("attach_screenshot"))
        .unwrap();
    assert_eq!(
        entry.result,
        Some(json!({ "window": id, "width": 1568, "height": 1045 }))
    );
    assert!(!format!("{entries:?}").contains("mimeType"));
    let after: Vec<Vec<String>> = vec![names(&run_dir(&base)), names(&base.join("data"))];
    assert_eq!(before, after);
    let leftovers: Vec<PathBuf> = std::fs::read_dir(&base)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(leftovers, vec![base.join("data")]);
    env.server.update(cx, |server, cx| server.detach(cx));
}

#[gpui::test]
async fn two_screenshot_requests_are_served_in_arrival_order(cx: &mut TestAppContext) {
    let (_temp, base) = short_temp();
    let (queued, queue) = smol::channel::unbounded();
    let env = Env::start_with(cx, test_options(&base, OWN), Some(queued));
    let capture = FakeCapture::new(Ok((3000, 2000)));
    env.server
        .update(cx, |server, _| register_with(server, capture.clone()));
    let window = cx.add_window(|_, _| Blank);
    cx.run_until_parked();
    let id = window.window_id().as_u64();
    let (socket, token) = (env.socket(cx), env.token(cx));

    let mut clients = Vec::new();
    for (call, max_side) in [(1, 256), (2, 512)] {
        let (socket, token) = (socket.clone(), token.clone());
        clients.push(
            off_thread(move || {
                let mut client = Client::connect(&socket, &token).unwrap();
                client.initialize();
                client.send_call(
                    call,
                    "attach_screenshot",
                    json!({ "window": id, "max_side": max_side }),
                );
                client
            })
            .await,
        );
        queue.recv().await.unwrap();
    }
    let answers = off_thread(move || {
        clients
            .into_iter()
            .map(|mut client| client.receive().unwrap())
            .collect::<Vec<_>>()
    })
    .await;
    let widths: Vec<u64> = answers
        .iter()
        .map(|answer| {
            let text = answer["result"]["content"][1]["text"].as_str().unwrap();
            serde_json::from_str::<Value>(text).unwrap()["width"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(widths, vec![256, 512]);
    let logged: Vec<Value> = env
        .log_entries(cx)
        .into_iter()
        .filter(|entry| entry.tool.as_deref() == Some("attach_screenshot"))
        .map(|entry| entry.arguments["max_side"].clone())
        .collect();
    assert_eq!(logged, vec![json!(256), json!(512)]);
    assert_eq!(capture.calls.get(), 2);
    assert_eq!(capture.frames_dropped.get(), 2);
    env.server.update(cx, |server, cx| server.detach(cx));
}
