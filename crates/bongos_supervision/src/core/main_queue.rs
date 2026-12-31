//! Acts the main thread takes with the app, queued from any thread.

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::App;

/// Something the main thread does with the app.
pub(crate) type MainJob = Box<dyn FnOnce(&mut App) + Send>;

/// Acts the main thread takes, queued from any thread and run in order. Nobody waits for them.
#[derive(Clone)]
pub(crate) struct MainQueue(mpsc::UnboundedSender<MainJob>);

impl MainQueue {
    /// A queue drained by a task of `cx`'s main thread.
    pub fn new(cx: &mut App) -> Self {
        let (sender, mut receiver) = mpsc::unbounded::<MainJob>();
        cx.spawn(async move |cx| {
            while let Some(job) = receiver.next().await {
                cx.update(|cx| job(cx));
            }
        })
        .detach();
        Self(sender)
    }

    pub fn run(&self, job: impl FnOnce(&mut App) + Send + 'static) {
        if self.0.unbounded_send(Box::new(job)).is_err() {
            log::warn!("supervision: the main thread stopped taking heal acts");
        }
    }
}
