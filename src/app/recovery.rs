use super::{Dialog, Ide, Task};
use crate::{
    editor::{Document, FILE_LIMIT, MAX_TABS},
    git,
    recovery::Checkpoint,
};
use anyhow::{Context, Result, ensure};
use eframe::egui::ViewportCommand;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(1);

impl Ide {
    pub(crate) fn schedule_recovery(&mut self) {
        if self.recovery_due.is_none() {
            self.recovery_due = Some(Instant::now() + INTERVAL);
            self.ctx.request_repaint_after(INTERVAL);
        }
    }

    pub(crate) fn clear_recovery(&mut self, path: &Path) -> Result<()> {
        if let Some(journal) = &mut self.recovery {
            journal.clear(path)?;
        }
        Ok(())
    }

    pub(super) fn flush_recovery(&mut self) -> Result<()> {
        if let Some(journal) = &mut self.recovery {
            Checkpoint::write_all(journal.collect(&self.docs, true)?)?;
        } else {
            ensure!(
                !self.docs.iter().any(Document::dirty),
                "Recovery storage is unavailable. Save or discard the unsaved tabs before leaving."
            );
        }
        Ok(())
    }

    pub(super) fn refresh_recovery(&mut self, now: Instant) {
        if self.recovery_busy || !self.recovery_due.is_some_and(|due| now >= due) {
            return;
        }
        self.recovery_due = None;
        let Some(journal) = &mut self.recovery else {
            return;
        };
        match journal.collect(&self.docs, false) {
            Ok(work) if !work.is_empty() => {
                self.recovery_busy = true;
                self.job(
                    async move {
                        Task::Recovery(
                            tokio::task::spawn_blocking(move || Checkpoint::write_all(work))
                                .await
                                .map_err(Into::into)
                                .and_then(|result| result),
                        )
                    },
                    false,
                );
            }
            Ok(_) => {}
            Err(error) => self.fail(error.context("Could not prepare unsaved recovery copies")),
        }
    }

    pub(super) fn finish_recovery(&mut self, result: Result<()>) {
        self.recovery_busy = false;
        if let Err(error) = result {
            if let Some(journal) = &mut self.recovery {
                journal.retry_writes();
            }
            self.fail(error.context("Could not save unsaved recovery copies"));
        }
    }

    pub(crate) fn keep_edits_and_quit(&mut self) -> Result<()> {
        ensure!(!self.file_busy(), "Wait for the file operation to finish");
        self.flush_recovery()?;
        self.close_ok = true;
        self.ctx.send_viewport_cmd(ViewportCommand::Close);
        Ok(())
    }

    fn pending_recovery(&self, index: usize) -> Result<&crate::recovery::Backup> {
        self.recovery
            .as_ref()
            .and_then(|journal| journal.pending.get(index))
            .context("That recovery copy is no longer available")
    }

    pub(crate) fn compare_recovery(&mut self, index: usize) -> Result<Dialog> {
        let backup = self.pending_recovery(index)?.clone();
        let workspace = self.workspace()?.clone();
        let id = self.sequence();
        self.job(
            async move {
                let result = tokio::task::spawn_blocking(move || -> Result<_> {
                    let path = workspace.root.join(backup.relative());
                    let (_, text) = backup.read()?;
                    let disk = workspace
                        .read_optional(&path, FILE_LIMIT)?
                        .unwrap_or_default();
                    Ok((
                        format!("Disk → recovered {}", backup.relative().display()),
                        git::text_diff(&disk, &text),
                    ))
                })
                .await
                .map_err(Into::into)
                .and_then(|r| r);
                Task::Compared(id, result)
            },
            false,
        );
        Ok(Dialog::Comparing(id))
    }

    pub(crate) fn restore_recovery(&mut self, index: usize) -> Result<()> {
        ensure!(!self.file_busy(), "Wait for the file operation to finish");
        let workspace = self.workspace()?.clone();
        let backup = self.pending_recovery(index)?;
        let path = workspace.root.join(backup.relative());
        workspace.relative(&path)?;
        let existing = self.docs.iter().position(|doc| doc.path == path);
        if let Some(index) = existing {
            ensure!(
                !self.docs[index].dirty(),
                "Save or close the open edits before restoring this copy"
            );
        } else {
            ensure!(
                self.docs.len() < MAX_TABS,
                "Close a file tab before restoring this copy"
            );
        }
        let (base, text) = backup.read()?;
        let disk = workspace.read_optional(&path, FILE_LIMIT);
        let document = Document::recovered(path.clone(), base, text, disk);
        let journal = self.recovery.as_mut().unwrap();
        if document.dirty() {
            journal.adopt(index, path.clone())?;
        } else {
            journal.discard(index)?;
        }
        document.set_dirty(&workspace);
        let selected = if let Some(index) = existing {
            self.docs[index].forget_widget(&self.ctx);
            self.docs[index] = document;
            index
        } else {
            self.docs.push(document);
            self.docs.len() - 1
        };
        self.select_doc(selected);
        self.selected_path = Some(path);
        self.status = "Recovery copy opened in the editor".into();
        Ok(())
    }

    pub(crate) fn save_conflict_copy(&mut self, source: &Path, name: &str) -> Result<()> {
        let workspace = self.workspace()?;
        let target: PathBuf = workspace.file_path(name.trim())?;
        ensure!(target != source, "Choose a different path for the copy");
        let document = self
            .docs
            .iter()
            .find(|doc| doc.path == source)
            .context("The editor buffer is closed")?;
        workspace.atomic_write(&target, &document.content(), true)?;
        self.status = format!("Saved a copy to {}", workspace.relative(&target)?.display());
        Ok(())
    }
}
