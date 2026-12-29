//! Action & Undo stack model for safe Recycle Bin deletion and 1-key quick-cull
//! move/copy operations (`Del`, `1`–`5`, `F`, `Ctrl+Z`).

use std::collections::VecDeque;
use std::path::PathBuf;

/// Reversible file-system action recorded after successful execution by `vitro-win32`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    /// File was silently sent to the Windows Recycle Bin (`IFileOperation`).
    RecycleDelete {
        original_path: PathBuf,
        folder_index: usize,
    },
    /// File was moved into a quick-cull destination folder (`1`–`5` / `F`).
    CullMove {
        source_path: PathBuf,
        dest_path: PathBuf,
        slot: u8,
        folder_index: usize,
    },
    /// File was copied into a quick-cull destination folder.
    CullCopy {
        source_path: PathBuf,
        dest_path: PathBuf,
        slot: u8,
    },
}

impl FileAction {
    /// Converts a completed action into the concrete inverse operation for the file worker.
    pub fn to_undo_command(&self) -> UndoCommand {
        match self {
            Self::RecycleDelete {
                original_path,
                folder_index,
            } => UndoCommand::RestoreFromRecycleBin {
                original_path: original_path.clone(),
                folder_index: *folder_index,
            },
            Self::CullMove {
                source_path,
                dest_path,
                folder_index,
                ..
            } => UndoCommand::MoveBack {
                current_path: dest_path.clone(),
                original_path: source_path.clone(),
                folder_index: *folder_index,
            },
            Self::CullCopy { dest_path, .. } => UndoCommand::RemoveCopiedFile {
                copied_path: dest_path.clone(),
            },
        }
    }

    /// Short user-facing description for glass toast notifications.
    pub fn summary(&self) -> String {
        match self {
            Self::RecycleDelete { original_path, .. } => format!(
                "Deleted {}",
                original_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
            ),
            Self::CullMove {
                dest_path, slot, ..
            } => format!(
                "Slot {slot}: moved to {}",
                dest_path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("folder")
            ),
            Self::CullCopy {
                dest_path, slot, ..
            } => format!(
                "Slot {slot}: copied to {}",
                dest_path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("folder")
            ),
        }
    }
}

/// Inverse filesystem instruction executed by `vitro-win32` when the user presses `Ctrl+Z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoCommand {
    /// Restores the most recently recycled item matching `original_path` from the Recycle Bin.
    RestoreFromRecycleBin {
        original_path: PathBuf,
        folder_index: usize,
    },
    /// Moves a culled file back from `current_path` to `original_path`.
    MoveBack {
        current_path: PathBuf,
        original_path: PathBuf,
        folder_index: usize,
    },
    /// Deletes the duplicate copy created by a copy-mode cull slot.
    RemoveCopiedFile { copied_path: PathBuf },
}

/// Bounded LIFO stack of undoable file operations.
#[derive(Debug, Clone)]
pub struct UndoStack {
    entries: VecDeque<FileAction>,
    capacity: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self::with_capacity(128)
    }
}

impl UndoStack {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            entries: VecDeque::with_capacity(cap.min(256)),
            capacity: cap,
        }
    }

    pub fn push(&mut self, action: FileAction) {
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(action);
    }

    /// Pops the latest recorded action together with its executable [`UndoCommand`].
    pub fn pop_undo(&mut self) -> Option<(FileAction, UndoCommand)> {
        let action = self.entries.pop_back()?;
        let cmd = action.to_undo_command();
        Some((action, cmd))
    }

    pub fn peek(&self) -> Option<&FileAction> {
        self.entries.back()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_stack_generates_exact_inverse_commands_and_enforces_capacity() {
        let mut stack = UndoStack::with_capacity(2);
        stack.push(FileAction::RecycleDelete {
            original_path: PathBuf::from(r"C:\photos\a.jpg"),
            folder_index: 0,
        });
        stack.push(FileAction::CullMove {
            source_path: PathBuf::from(r"C:\photos\b.jpg"),
            dest_path: PathBuf::from(r"C:\photos\_picks\b.jpg"),
            slot: 1,
            folder_index: 1,
        });
        stack.push(FileAction::CullCopy {
            source_path: PathBuf::from(r"C:\photos\c.jpg"),
            dest_path: PathBuf::from(r"C:\photos\_selects\c.jpg"),
            slot: 3,
        });

        assert_eq!(stack.len(), 2); // oldest RecycleDelete evicted

        let (_, cmd1) = stack.pop_undo().expect("pop copy");
        assert_eq!(
            cmd1,
            UndoCommand::RemoveCopiedFile {
                copied_path: PathBuf::from(r"C:\photos\_selects\c.jpg")
            }
        );

        let (_, cmd2) = stack.pop_undo().expect("pop move");
        assert_eq!(
            cmd2,
            UndoCommand::MoveBack {
                current_path: PathBuf::from(r"C:\photos\_picks\b.jpg"),
                original_path: PathBuf::from(r"C:\photos\b.jpg"),
                folder_index: 1,
            }
        );

        assert!(stack.pop_undo().is_none());
    }
}
