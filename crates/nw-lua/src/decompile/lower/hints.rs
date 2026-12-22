//! What a failed attempt at a function shows about its code.
//!
//! Lowering reads code once from start to end and takes the usual reading of a shape
//! that has several. When that leads nowhere, the failure names the reading to take
//! next time, and the function is lowered again.

use std::collections::{BTreeMap, HashSet};

/// A reading to take instead of the usual one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hint {
    /// The write at this pc starts a new value, though a local used the register.
    Fresh(usize),
    /// The conditional jump at this pc closes a `repeat` loop that starts where the
    /// loop around it does.
    InnerRepeat(usize),
    /// `repeat ... until true` spans these pcs. It compiles to nothing but the jumps
    /// of its `break`s.
    Once { start: usize, end: usize },
    /// More locals would be in scope than Lua allows, so `do` blocks end some.
    CloseScopes,
}

/// Hints collected so far for one function.
#[derive(Debug, Clone, Default)]
pub(super) struct Hints {
    fresh: HashSet<usize>,
    inner_repeats: HashSet<usize>,
    /// Ends of the `repeat ... until true` loops at each start, inner ones first.
    once: BTreeMap<usize, Vec<usize>>,
    closes_scopes: bool,
}

impl Hints {
    /// Add a hint. Returns whether it is new.
    pub(super) fn insert(&mut self, hint: Hint) -> bool {
        match hint {
            Hint::Fresh(pc) => self.fresh.insert(pc),
            Hint::InnerRepeat(pc) => self.inner_repeats.insert(pc),
            Hint::CloseScopes => !std::mem::replace(&mut self.closes_scopes, true),
            Hint::Once { start, end } => {
                let ends = self.once.entry(start).or_default();
                let position = ends.binary_search(&end);
                if let Err(position) = position {
                    ends.insert(position, end);
                }
                position.is_err()
            }
        }
    }

    pub(super) fn closes_scopes(&self) -> bool {
        self.closes_scopes
    }

    pub(super) fn is_fresh(&self, pc: usize) -> bool {
        self.fresh.contains(&pc)
    }

    pub(super) fn is_inner_repeat(&self, pc: usize) -> bool {
        self.inner_repeats.contains(&pc)
    }

    /// The ends of the `repeat ... until true` loops starting at `pc`, inner first.
    pub(super) fn once_ends(&self, pc: usize) -> &[usize] {
        self.once.get(&pc).map_or(&[], Vec::as_slice)
    }
}
