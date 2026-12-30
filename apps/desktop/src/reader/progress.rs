//! One latest-value mailbox per open reader. No database work or timer-driven
//! redraws on the event loop. The movement ticket also covers close/reopen.
use super::DesktopReader;
use rebook_app_core::sync::ProgressSave;
use std::sync::Arc;
use std::time::Duration;
use tokio::{runtime::Runtime, sync::watch, time::Instant};

const QUIET: Duration = Duration::from_millis(300);
const MAX_WAIT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct ProgressWriter {
    pending: Option<ProgressSave>,
    sender: Option<watch::Sender<Arc<ProgressSave>>>,
}

impl DesktopReader {
    pub(crate) fn cloud_resume_check(
        &self,
    ) -> Option<
        impl FnOnce() -> Option<(
            crate::sync::SyncStore,
            String,
            rebook_publication::LocatorV1,
        )> + Send
        + 'static,
    > {
        let store = self.progress_store.clone()?;
        let book = self.book_id.clone();
        let baseline = self.progress_locator();
        let pending = store.prepare_progress_save(&book, baseline.clone());
        Some(move || {
            // Don't offer an old cloud position while the local movement is
            // still waiting for the debounce timer.
            if let Some(save) = pending
                && let Err(error) = save.save()
            {
                tracing::warn!(%error, "failed to save progress before checking cloud position");
                return None;
            }
            Some((store, book, baseline))
        })
    }

    pub(super) fn save_navigation_progress(&mut self) {
        if let Some(store) = &self.progress_store {
            store.wake().allow_progress(&self.book_id);
            self.persist_progress();
        }
    }

    pub(crate) fn progress_save(&self) -> Option<ProgressSave> {
        self.progress_store
            .as_ref()?
            .prepare_progress_save(&self.book_id, self.progress_locator())
    }

    pub(super) fn persist_progress(&mut self) {
        self.progress_writer.pending = self.progress_save();
    }

    pub(super) fn dispatch_progress(&mut self, runtime: &Runtime) {
        let writer = &mut self.progress_writer;
        let Some(save) = writer.pending.take() else {
            return;
        };
        let save = Arc::new(save);
        if let Some(sender) = &writer.sender {
            sender.send_replace(save);
        } else {
            let (sender, receiver) = watch::channel(save);
            writer.sender = Some(sender);
            runtime.spawn(write_progress(receiver));
        }
    }
}

async fn write_progress(mut receiver: watch::Receiver<Arc<ProgressSave>>) {
    loop {
        let limit = Instant::now() + MAX_WAIT;
        loop {
            let due = (Instant::now() + QUIET).min(limit);
            if !matches!(
                tokio::time::timeout_at(due, receiver.changed()).await,
                Ok(Ok(()))
            ) || Instant::now() >= limit
            {
                break;
            }
        }
        // Release the watch guard before dispatch. A busy database must never
        // hold up publication of the next location from the UI thread.
        let save = Arc::clone(&receiver.borrow_and_update());
        match tokio::task::spawn_blocking(move || save.save()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "failed to persist reading progress"),
            Err(error) => tracing::warn!(%error, "reading progress worker stopped"),
        }
        if receiver.changed().await.is_err() {
            break;
        }
    }
}
