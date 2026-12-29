//! Dedicated single background thread for folder enumeration (`StrCmpLogicalW`),
//! silent Recycle Bin deletion, 1-key quick-cull move/copy, and `Ctrl+Z` undo execution.
//!
//! Guarantees the UI / D3D11 render thread never blocks on synchronous filesystem or Shell COM I/O.

use std::path::PathBuf;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{unbounded, Sender};
use vitro_core::{AppEvent, CullActionMode, UndoCommand};
use vitro_win32::{PlatformFileOps, Win32FileOps, WindowWaker};

/// Tasks queued from the UI thread to the background file-ops worker.
#[derive(Debug, Clone)]
pub enum FileWorkerTask {
    ScanFolder {
        active_file: PathBuf,
    },
    DeleteToRecycleBin {
        path: PathBuf,
        folder_index: usize,
    },
    CullFile {
        source: PathBuf,
        dest_dir: PathBuf,
        mode: CullActionMode,
        slot: u8,
        folder_index: usize,
    },
    ExecuteUndo {
        command: UndoCommand,
    },
}

/// Handle to the background Folder & File-Op worker thread.
pub struct FileWorker {
    tx: Option<Sender<FileWorkerTask>>,
    handle: Option<JoinHandle<()>>,
}

impl FileWorker {
    /// Spawns the dedicated Folder & File-Op worker thread.
    pub fn spawn(event_tx: Sender<AppEvent>, waker: WindowWaker) -> std::io::Result<Self> {
        let (tx, rx) = unbounded::<FileWorkerTask>();
        let handle = thread::Builder::new()
            .name("vitro-file-worker".into())
            .spawn(move || {
                let ops = Win32FileOps;
                while let Ok(task) = rx.recv() {
                    let event = match task {
                        FileWorkerTask::ScanFolder { active_file } => {
                            let _span = vitro_trace::span("file_worker", "scan_folder");
                            match ops.enumerate_sibling_images(&active_file) {
                                Ok((entries, active_index)) => AppEvent::FolderScanned {
                                    entries,
                                    active_index,
                                },
                                Err(e) => AppEvent::FileOpFailed {
                                    message: format!("Folder scan failed: {e}"),
                                },
                            }
                        }
                        FileWorkerTask::DeleteToRecycleBin { path, folder_index } => {
                            let _span = vitro_trace::span("file_worker", "recycle_delete");
                            match ops.delete_to_recycle_bin(&path, folder_index) {
                                Ok(action) => {
                                    let message = format!("{} (Ctrl+Z to undo)", action.summary());
                                    AppEvent::FileOpCompleted { action, message }
                                }
                                Err(e) => AppEvent::FileOpFailed {
                                    message: format!("Delete failed: {e}"),
                                },
                            }
                        }
                        FileWorkerTask::CullFile {
                            source,
                            dest_dir,
                            mode,
                            slot,
                            folder_index,
                        } => {
                            let _span = vitro_trace::span("file_worker", "cull_file");
                            match ops.cull_file(&source, &dest_dir, mode, slot, folder_index) {
                                Ok(action) => {
                                    let message = action.summary();
                                    AppEvent::FileOpCompleted { action, message }
                                }
                                Err(e) => AppEvent::FileOpFailed {
                                    message: format!("Cull slot {slot} failed: {e}"),
                                },
                            }
                        }
                        FileWorkerTask::ExecuteUndo { command } => {
                            let _span = vitro_trace::span("file_worker", "execute_undo");
                            let folder_index = match &command {
                                UndoCommand::RestoreFromRecycleBin { folder_index, .. }
                                | UndoCommand::MoveBack { folder_index, .. } => Some(*folder_index),
                                UndoCommand::RemoveCopiedFile { .. } => None,
                            };
                            match ops.execute_undo(&command) {
                                Ok(restored_path) => {
                                    let message = match &restored_path {
                                        Some(p) => format!(
                                            "Restored {}",
                                            p.file_name()
                                                .and_then(|n| n.to_str())
                                                .unwrap_or("file")
                                        ),
                                        None => "Undid file copy".to_string(),
                                    };
                                    AppEvent::UndoCompleted {
                                        restored_path,
                                        folder_index,
                                        message,
                                    }
                                }
                                Err(e) => AppEvent::FileOpFailed {
                                    message: format!("Undo failed: {e}"),
                                },
                            }
                        }
                    };

                    if event_tx.send(event).is_err() {
                        break;
                    }
                    waker.wake();
                }
            })?;

        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    /// Enqueues a file operation onto the background thread without blocking the UI.
    pub fn send(&self, task: FileWorkerTask) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(task);
        }
    }
}

impl Drop for FileWorker {
    fn drop(&mut self) {
        // Closing the sender terminates the worker loop cleanly.
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
