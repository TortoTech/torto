//! Source parsing and annotation persistence never run on the UI thread.
use super::*;
use rebook_app_core::highlights::selection::{HighlightMatch, SelectionAction, has_highlight};
use std::sync::mpsc;

enum AnnotationChange {
    Reload(Vec<StoredHighlight>),
    Update(StoredHighlight),
    Remove(String),
    Unchanged,
}

struct PendingAnnotationEdit {
    result: mpsc::Receiver<Result<AnnotationChange, String>>,
    completion: Option<AnnotationCompletion>,
}

enum AnnotationCompletion {
    Selection { close_selection: bool },
    Thought { focus: Option<String> },
    Delete,
}

#[derive(Default)]
pub(super) struct AnnotationEdits {
    pub(super) deletion: Option<super::annotation_delete::DeleteConfirmation>,
    pub(super) delete_menu: Option<egui::Id>,
    context: Option<egui::Context>,
    pending: Option<PendingAnnotationEdit>,
}

impl AnnotationEdits {
    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
}

impl DesktopReader {
    pub(super) fn poll_annotation_edits(&mut self, ctx: &egui::Context) {
        self.annotation_edits.context = Some(ctx.clone());
        let Some(pending) = &self.annotation_edits.pending else {
            return;
        };
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("Annotation worker stopped".into()),
        };
        let completion = self
            .annotation_edits
            .pending
            .take()
            .and_then(|edit| edit.completion);
        match result {
            Ok(change) => {
                match change {
                    AnnotationChange::Unchanged => {}
                    AnnotationChange::Reload(rows) => self.highlights = rows,
                    AnnotationChange::Update(row) => {
                        if let Some(slot) =
                            self.highlights.iter_mut().find(|slot| slot.id == row.id)
                        {
                            slot.note = row.note;
                        }
                    }
                    AnnotationChange::Remove(id) => {
                        self.highlights.retain(|row| row.id != id);
                        if self.selected_highlight_id.as_deref() == Some(&id) {
                            self.selected_highlight_id = None;
                        }
                    }
                }
                let mut preferred = None;
                match completion {
                    Some(AnnotationCompletion::Selection { close_selection }) => {
                        if close_selection {
                            self.cancel_text_selection();
                        }
                        if self.annotation_note_draft.take().is_some() && !close_selection {
                            self.ui.focus_actions_visible = false;
                            ctx.memory_mut(egui::Memory::stop_text_input);
                        }
                        self.selected_highlight_id = None;
                    }
                    Some(AnnotationCompletion::Thought { focus }) => {
                        if let Some(popup) = self.thought_popup.as_mut()
                            && (popup.adding.take().is_some() || popup.editing.take().is_some())
                        {
                            ctx.memory_mut(egui::Memory::stop_text_input);
                        }
                        preferred = focus;
                    }
                    Some(AnnotationCompletion::Delete) | None => {}
                }
                self.refresh_thought_popup(preferred.as_deref());
                self.bump_scene_revision();
                self.error = None;
            }
            Err(error) => self.error = Some(format!("保存标注失败：{error}")),
        }
    }

    pub(super) fn detach_thought_edit(&mut self) {
        if let Some(pending) = &mut self.annotation_edits.pending
            && matches!(
                pending.completion,
                Some(AnnotationCompletion::Thought { .. })
            )
        {
            pending.completion = None;
        }
    }

    fn start_annotation_edit(
        &mut self,
        completion: AnnotationCompletion,
        edit: impl FnOnce(HighlightStore) -> crate::highlights::HighlightResult<AnnotationChange>
        + Send
        + 'static,
    ) {
        if self.annotation_edits.is_pending() {
            return;
        }
        let store = self.highlight_store.clone();
        let context = self.annotation_edits.context.clone();
        let (send, result) = mpsc::channel();
        self.annotation_edits.pending = Some(PendingAnnotationEdit {
            result,
            completion: Some(completion),
        });
        std::thread::spawn(move || {
            let result = edit(store).map_err(|error| error.to_string());
            if send.send(result).is_ok()
                && let Some(ctx) = context
            {
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn save_selection_annotation(
        &mut self,
        ranges: Vec<SourceRange>,
        text: String,
        note: Option<String>,
        action: SelectionAction,
        close_selection: bool,
    ) {
        if note.as_ref().is_some_and(|note| note.trim().is_empty()) {
            return;
        }
        let requested = StoredHighlight::with_note(self.book_id.clone(), ranges, text, note);
        let source = self.rewrite_source.clone();
        self.start_annotation_edit(
            AnnotationCompletion::Selection { close_selection },
            move |store| {
                store
                    .save_selection(source.as_ref(), requested, action)
                    .map(AnnotationChange::Reload)
            },
        );
    }

    pub(super) fn save_popup_thought(
        &mut self,
        ranges: Vec<SourceRange>,
        text: String,
        note: String,
    ) {
        if ranges.is_empty() || note.trim().is_empty() {
            return;
        }
        let requested = StoredHighlight::with_note(self.book_id.clone(), ranges, text, Some(note));
        let source = self.rewrite_source.clone();
        self.start_annotation_edit(
            AnnotationCompletion::Thought {
                focus: Some(requested.id.clone()),
            },
            move |store| {
                store
                    .save_selection(source.as_ref(), requested, SelectionAction::Add)
                    .map(AnnotationChange::Reload)
            },
        );
    }

    pub(super) fn remove_confirmed_highlight(&mut self, id: String) {
        self.start_annotation_edit(
            AnnotationCompletion::Delete,
            move |mut store| {
                store.remove(&id)?;
                Ok(AnnotationChange::Remove(id))
            },
        );
    }

    pub(super) fn update_highlight_note(&mut self, id: &str, note: &str) {
        let note = note.trim();
        if note.is_empty() {
            return;
        }
        let Some(mut row) = self.highlights.iter().find(|row| row.id == id).cloned() else {
            return;
        };
        row.note = Some(note.to_owned());
        self.start_annotation_edit(
            AnnotationCompletion::Thought { focus: None },
            move |mut store| {
                if store.update(&row)? {
                    Ok(AnnotationChange::Update(row))
                } else {
                    Ok(AnnotationChange::Unchanged)
                }
            },
        );
    }

    pub(super) fn toggle_selected_highlight(&mut self) {
        if let Some(selection) = &self.selection {
            let action = if self.selected_highlight_exists() {
                SelectionAction::Remove(HighlightMatch::Contains)
            } else {
                SelectionAction::Add
            };
            self.save_selection_annotation(
                selection.ranges.clone(),
                selection.text.clone(),
                None,
                action,
                true,
            );
        }
    }

    pub(super) fn selected_highlight_exists(&self) -> bool {
        self.selection.as_ref().is_some_and(|selection| {
            has_highlight(&self.highlights, &selection.ranges, HighlightMatch::Contains)
        })
    }
}
