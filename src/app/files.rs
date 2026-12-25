use super::{Ide, Task, label};
use crate::editor::{self, LargeDocument, Save};
use anyhow::Result;
use std::path::PathBuf;

impl Ide {
    pub(super) fn file_busy(&self) -> bool {
        !self.saving.is_empty() || self.deleting.is_some()
    }

    pub fn save_file(&mut self, all: bool) {
        self.start_saves(all, false);
    }

    pub(crate) fn start_saves(&mut self, all: bool, overwrite: bool) {
        if self.file_busy() {
            self.fail("Wait for the current file operation to finish");
            return;
        }
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let saves: Vec<_> = self
            .docs
            .iter()
            .enumerate()
            .filter(|(i, d)| (all || self.selected == Some(*i)) && (overwrite || d.dirty()))
            .map(|(_, d)| d.snapshot_for_save(overwrite))
            .collect();
        if saves.is_empty() {
            return;
        }
        self.saving.extend(saves.iter().map(|s| s.path.clone()));
        workspace
            .dirty
            .lock()
            .unwrap()
            .extend(self.saving.iter().cloned());
        self.status = "Saving…".into();
        self.job(
            async move {
                Task::Saved(
                    tokio::task::spawn_blocking(move || {
                        saves
                            .into_iter()
                            .map(|mut save| {
                                let result = save.write(&workspace);
                                (save, result)
                            })
                            .collect()
                    })
                    .await
                    .map_err(Into::into),
                )
            },
            false,
        );
    }

    pub(super) fn finish_saves(&mut self, result: Result<Vec<(Save, Result<()>)>>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let paths = std::mem::take(&mut self.saving);
        self.refresh_paths.extend(paths.iter().cloned());
        let mut failures = Vec::new();
        let mut saved = 0;
        match result {
            Ok(items) => {
                for (save, result) in items {
                    let Some(doc) = self.docs.iter_mut().find(|doc| doc.path == save.path) else {
                        continue;
                    };
                    match result {
                        Ok(()) => {
                            doc.finish_save(save);
                            saved += 1;
                            if let Some(journal) = &mut self.recovery
                                && let Err(error) = journal.clear(&doc.path)
                            {
                                failures.push(format!("{} · {error}", label(&doc.path)));
                            }
                        }
                        Err(error) => {
                            if save.expected.is_some() {
                                doc.conflict = save.expected;
                            }
                            failures.push(format!("{} · {error}", label(&doc.path)));
                        }
                    }
                }
            }
            Err(error) => failures.push(error.to_string()),
        }
        for doc in self.docs.iter().filter(|d| paths.contains(&d.path)) {
            doc.set_dirty(&workspace);
        }
        self.schedule_recovery();
        if failures.is_empty() {
            self.status = format!("Saved {saved} file{}", if saved == 1 { "" } else { "s" });
        } else {
            self.fail(failures.join("\n"));
        }
    }
}

pub struct Replacement {
    path: PathBuf,
    original: ropey::Rope,
    updated: LargeDocument,
}

impl Ide {
    pub(crate) fn replace_large(
        &mut self,
        path: PathBuf,
        original: ropey::Rope,
        query: String,
        replace: String,
    ) {
        self.status = "Replacing matches…".into();
        self.job(
            async move {
                let result = tokio::task::spawn_blocking(move || -> Result<_> {
                    let Some(text) = editor::replace_all(&original.to_string(), &query, &replace)?
                    else {
                        return Ok(None);
                    };
                    Ok(Some(Box::new(Replacement {
                        path,
                        original,
                        updated: LargeDocument::new(&text),
                    })))
                })
                .await
                .map_err(Into::into)
                .and_then(|r| r);
                Task::Replaced(result)
            },
            false,
        );
    }

    pub(super) fn finish_replace(
        &mut self,
        result: Result<Option<Box<Replacement>>>,
    ) -> Result<()> {
        let Some(work) = result? else {
            self.status = "No replacements made".into();
            return Ok(());
        };
        let workspace = self.workspace()?.clone();
        let Some(doc) = self.docs.iter_mut().find(|doc| doc.path == work.path) else {
            return Ok(());
        };
        let Some(large) = &mut doc.large else {
            return Ok(());
        };
        anyhow::ensure!(
            large.rope.is_instance(&work.original),
            "The document changed. Run Replace All again."
        );
        let mut dirty = workspace.dirty.lock().unwrap();
        dirty.insert(doc.path.clone());
        large.apply_replacement(work.updated);
        doc.revision = doc.revision.wrapping_add(1);
        drop(dirty);
        self.schedule_recovery();
        self.status = "Replaced all matches".into();
        Ok(())
    }
}
