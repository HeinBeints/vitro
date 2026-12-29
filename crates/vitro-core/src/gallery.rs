//! Folder navigation state, generational decode cancellation, and direction-biased
//! ring-buffer prefetch scheduling (`[N+1, N-1, N+2, N-2, N+3]` or ahead when scrubbing).

use std::path::{Path, PathBuf};

/// Scheduling priority for decode worker requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DecodePriority {
    /// Background speculative neighbor prefetch.
    Prefetch = 0,
    /// Immediate user-visible active image (Phase 0 or current navigation target).
    Immediate = 1,
}

/// Manages the Explorer-sorted sibling file list, active index, scrubbing direction,
/// and monotonic decode generation counter.
#[derive(Debug, Clone, Default)]
pub struct FolderState {
    entries: Vec<PathBuf>,
    current_index: Option<usize>,
    generation: u64,
    /// `-1` = scrubbing backward, `0` = stationary, `+1` = scrubbing forward.
    last_direction: i8,
    consecutive_same_dir: u32,
}

impl FolderState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the directory listing after Explorer-sorted enumeration completes.
    pub fn set_entries(&mut self, entries: Vec<PathBuf>, active_index: Option<usize>) {
        self.entries = entries;
        self.current_index = active_index.filter(|&i| i < self.entries.len());
    }

    /// Sets the active file before folder enumeration finishes (Phase 0 fast path).
    pub fn set_single_active(&mut self, path: PathBuf) -> u64 {
        self.entries = vec![path];
        self.current_index = Some(0);
        self.bump_generation()
    }

    #[inline]
    pub fn entries(&self) -> &[PathBuf] {
        &self.entries
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    #[inline]
    pub fn current_path(&self) -> Option<&Path> {
        self.current_index
            .and_then(|i| self.entries.get(i))
            .map(PathBuf::as_path)
    }

    /// Monotonic generation counter incremented on every active image change so stale
    /// decodes cancel instantaneously without blocking arrow-key scrubbing.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.generation
    }

    /// Steps forward (`delta > 0`) or backward (`delta < 0`) with wrap-around disabled
    /// at ends (clamped) or wrap enabled via `wrap`.
    pub fn step(&mut self, delta: isize, wrap: bool) -> Option<(usize, &Path, u64)> {
        if self.entries.is_empty() {
            return None;
        }
        let len = self.entries.len() as isize;
        let cur = self.current_index.unwrap_or(0) as isize;
        let next = if wrap {
            (cur + delta).rem_euclid(len) as usize
        } else {
            (cur + delta).clamp(0, len - 1) as usize
        };

        if Some(next) == self.current_index {
            return None;
        }

        let dir = delta.signum() as i8;
        if dir != 0 && dir == self.last_direction {
            self.consecutive_same_dir = self.consecutive_same_dir.saturating_add(1);
        } else {
            self.last_direction = dir;
            self.consecutive_same_dir = 1;
        }

        self.current_index = Some(next);
        let gen = self.bump_generation();
        Some((next, self.entries[next].as_path(), gen))
    }

    /// Jumps to the first (`Home`) or last (`End`) file in the directory.
    pub fn jump_to(&mut self, index: usize) -> Option<(usize, &Path, u64)> {
        if index >= self.entries.len() || Some(index) == self.current_index {
            return None;
        }
        self.last_direction = 0;
        self.consecutive_same_dir = 0;
        self.current_index = Some(index);
        let gen = self.bump_generation();
        Some((index, self.entries[index].as_path(), gen))
    }

    /// Removes the entry at `index` (e.g., after Recycle Bin delete or cull move)
    /// and selects the next surviving sibling.
    pub fn remove_at(&mut self, index: usize) -> Option<(usize, &Path, u64)> {
        if index >= self.entries.len() {
            return None;
        }
        self.entries.remove(index);
        if self.entries.is_empty() {
            self.current_index = None;
            self.bump_generation();
            return None;
        }
        let next = index.min(self.entries.len() - 1);
        self.current_index = Some(next);
        let gen = self.bump_generation();
        Some((next, self.entries[next].as_path(), gen))
    }

    /// Reinserts a restored file (after `Ctrl+Z` undo) and selects it.
    pub fn insert_and_select(&mut self, index: usize, path: PathBuf) -> (usize, &Path, u64) {
        let clamped = index.min(self.entries.len());
        self.entries.insert(clamped, path);
        self.current_index = Some(clamped);
        let gen = self.bump_generation();
        (clamped, self.entries[clamped].as_path(), gen)
    }

    /// Computes prioritized neighbor paths to prefetch into the ring-buffer cache.
    ///
    /// - When scrubbing rapidly in one direction (`consecutive_same_dir >= 2`),
    ///   biases strictly ahead: `[N+1, N+2, N+3, N+4]` (or backward `N-1..N-4`).
    /// - Otherwise uses balanced bidirectional order: `[N+1, N-1, N+2, N-2, N+3]`.
    pub fn prefetch_targets(&self, count: usize) -> Vec<(usize, PathBuf)> {
        let Some(cur) = self.current_index else {
            return Vec::new();
        };
        if self.entries.len() <= 1 || count == 0 {
            return Vec::new();
        }

        let offsets: Vec<isize> = if self.consecutive_same_dir >= 2 && self.last_direction != 0 {
            let dir = self.last_direction as isize;
            (1..=(count as isize)).map(|k| k * dir).collect()
        } else {
            let mut v = Vec::with_capacity(count);
            let mut step = 1isize;
            while v.len() < count {
                v.push(step);
                if v.len() < count {
                    v.push(-step);
                }
                step += 1;
            }
            v
        };

        let len = self.entries.len() as isize;
        let mut out = Vec::with_capacity(count);
        for off in offsets {
            let idx = cur as isize + off;
            if idx >= 0 && idx < len {
                let u = idx as usize;
                out.push((u, self.entries[u].clone()));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefetch_biases_ahead_during_fast_scrubbing() {
        let mut folder = FolderState::new();
        let files: Vec<PathBuf> = (0..10)
            .map(|i| PathBuf::from(format!("img_{i}.png")))
            .collect();
        folder.set_entries(files, Some(3));

        // Stationary -> balanced [4, 2, 5, 1, 6]
        let balanced: Vec<usize> = folder
            .prefetch_targets(5)
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        assert_eq!(balanced, vec![4, 2, 5, 1, 6]);

        // Hold Right Arrow (2 consecutive forward steps: 3 -> 4 -> 5)
        folder.step(1, false);
        folder.step(1, false);
        let ahead: Vec<usize> = folder
            .prefetch_targets(4)
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        assert_eq!(ahead, vec![6, 7, 8, 9]);
    }
}
