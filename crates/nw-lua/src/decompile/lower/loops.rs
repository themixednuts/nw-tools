//! Lowers `while`, `repeat` and `for`.

use std::{cell::Cell, ops::Range, rc::Rc};

use crate::{
    bytecode::SemanticOp as Op,
    decompile::ast::{Block, Expr, Name, Stmt},
};

use super::control::Frame;
use super::stack::{Local, Machine, Step, Truncated, expressions, unsupported};

/// A loop being lowered.
#[derive(Debug)]
pub(super) struct Loop {
    /// Where the loop starts. `repeat ... until true` never goes back there.
    pub(super) header: Option<usize>,
    /// The jump that closes the loop.
    back: usize,
    /// The first pc after the loop, where `break` goes.
    pub(super) exit: usize,
    /// Block nesting of the body.
    pub(super) depth: usize,
    pub(super) is_repeat: bool,
    /// The condition of a `repeat`, once its end is lowered.
    pub(super) until: Option<Expr>,
}

impl Machine<'_> {
    /// Return whether the current block is the body of a `repeat`, which its condition
    /// ends. A jump past that condition is a `break`.
    pub(super) fn is_repeat_body(&self) -> bool {
        self.loops
            .last()
            .is_some_and(|current| current.is_repeat && current.depth == self.depth)
    }

    pub(super) fn leaves_loop(&self, target: usize) -> bool {
        self.loops
            .last()
            .is_some_and(|current| self.is_same(target, current.exit))
    }

    /// The jump closing the `while` or `repeat` loop that starts at `pc`, unless that
    /// loop is already being lowered.
    pub(super) fn loop_at(&self, pc: usize) -> Option<usize> {
        let jumps = self.code.back_jumps(pc);
        let last = *jumps.last()?;
        let Some(current) = self
            .loops
            .iter()
            .rev()
            .find(|current| current.header == Some(pc))
        else {
            return Some(last);
        };
        // A `while true` or `repeat` body can start with a loop of its own.
        jumps.iter().rev().copied().find(|jump| {
            *jump < current.back
                && (self.hints.is_inner_repeat(*jump)
                    || self.code.is_plain_jump(*jump)
                        && (current.is_repeat
                            || self.code.is_endless(*jump)
                            || self.has_break_to(pc..*jump, jump + 1)))
        })
    }

    /// The end of the outermost `repeat ... until true` at `pc` that is not being
    /// lowered yet.
    pub(super) fn once_loop_at(&self, pc: usize) -> Option<usize> {
        let is_open = |end| {
            self.loops
                .iter()
                .any(|current| current.header.is_none() && current.exit == end)
        };
        let ends = self.hints.once_ends(pc);
        ends.iter().rev().copied().find(|end| !is_open(*end))
    }

    pub(super) fn once_loop(&mut self, start: usize, exit: usize) -> Step<usize> {
        self.declare_live(exit, start)?;
        self.loops.push(Loop {
            header: None,
            back: exit,
            exit,
            depth: self.depth + 1,
            is_repeat: true,
            until: None,
        });
        let body = self.block(start..exit, Vec::new(), &[exit])?;
        self.loops.pop();
        self.statements.push(Stmt::Repeat {
            body: without_last_do(body),
            cond: Expr::True,
        });
        Ok(exit)
    }

    fn has_break_to(&self, body: Range<usize>, exit: usize) -> bool {
        // The setup jump of a `for` goes to its test.
        let mut body = body;
        self.code.op(exit) != Op::TForLoop
            && body.any(|pc| {
                self.code.is_reachable(pc)
                    && self.code.is_plain_jump(pc)
                    && self.code.target(pc) == exit
                    && pc + 1 != exit
            })
    }

    pub(super) fn loop_statement(&mut self, header: usize, back: usize) -> Step<usize> {
        let exit = back + 1;
        self.declare_live(exit, header)?;
        let is_repeat = !self.code.is_plain_jump(back);
        self.loops.push(Loop {
            header: Some(header),
            back,
            exit,
            depth: self.depth + 1,
            is_repeat,
            until: None,
        });
        let mut condition = None;
        let body = self.block_with(Vec::new(), &[exit], |machine| {
            if is_repeat {
                return machine.run(header..exit);
            }
            // The condition is part of the block that `back` ends.
            machine.frames.push(Frame {
                end: back,
                statement: header,
            });
            let found = machine.while_condition(header, back)?;
            machine.frames.pop();
            let start = match found {
                Some((cond, start)) => {
                    condition = Some(cond);
                    start
                }
                None => header,
            };
            machine.run(start..back)
        })?;
        let until = self.loops.pop().and_then(|current| current.until);
        self.statements.push(match (is_repeat, until) {
            (false, _) => Stmt::While {
                cond: condition.unwrap_or(Expr::True),
                body,
            },
            (true, Some(cond)) => Stmt::Repeat {
                body: without_last_do(body),
                cond,
            },
            (true, None) => return unsupported(back, "loop ends without its condition"),
        });
        Ok(exit)
    }

    /// Lower the condition of a `while` loop, and return the pc its body starts at.
    fn while_condition(&mut self, header: usize, back: usize) -> Step<Option<(Expr, usize)>> {
        self.sync_scopes(header)?;
        let conditions = self.conditions(None, header, back)?;
        Ok(self
            .longest(&conditions, |machine, target, _| {
                machine.leaves_loop(target).then_some(())
            })
            .map(|(cond, (), after)| (cond, after)))
    }

    pub(super) fn numeric_for(&mut self, pc: usize) -> Step<usize> {
        let first = self.code.a(pc);
        let back = self.code.target(pc);
        if back <= pc
            || self.code.op(back) != Op::ForLoop
            || self.code.a(back) != first
            || self.code.target(back) != pc + 1
        {
            return unsupported(pc, "numeric for has no matching end");
        }
        let slots = self.take_list(pc, first..first + 3)?;
        let mut bounds = expressions(pc, slots, Truncated::Bare)?.into_iter();
        let (Some(start), Some(stop), Some(step)) = (bounds.next(), bounds.next(), bounds.next())
        else {
            return unsupported(pc, "numeric for has no bounds");
        };
        self.locals.truncate(first);
        self.declare_live(back + 1, pc)?;
        let (names, body) = self.for_body(pc + 1..back, first, 1)?;
        let Some(var) = names.into_iter().next() else {
            return unsupported(pc, "numeric for has no variable");
        };
        self.statements.push(Stmt::NumericFor {
            var,
            start,
            stop,
            step: (step != Expr::Number(1.0)).then(|| Box::new(step)),
            body,
        });
        Ok(back + 1)
    }

    pub(super) fn generic_for(&mut self, pc: usize, test: usize) -> Step<usize> {
        let first = self.code.a(test);
        let count = self.code.c(test);
        let slots = self.take_list(pc, first..first + 3)?;
        let mut exprs = expressions(pc, slots, Truncated::Bare)?;
        while exprs.len() > 1 && exprs.last() == Some(&Expr::Nil) {
            exprs.pop();
        }
        self.locals.truncate(first);
        self.declare_live(test + 2, pc)?;
        let (names, body) = self.for_body(pc + 1..test, first, count)?;
        self.statements
            .push(Stmt::GenericFor { names, exprs, body });
        Ok(test + 2)
    }

    /// Lower a `for` body whose `count` variables follow the loop's three registers.
    fn for_body(
        &mut self,
        body: Range<usize>,
        first: usize,
        count: usize,
    ) -> Step<(Vec<Name>, Block)> {
        if self.locals.len() != first {
            return unsupported(body.start, "for loop registers do not follow the locals");
        }
        let names = (first + 3..first + 3 + count)
            .map(|reg| {
                let debug = self
                    .names
                    .debug_locals()
                    .find(|local| self.has_scopes && local.start == body.start && local.reg == reg)
                    .cloned();
                match debug {
                    Some(debug) => self.names.debug_local(&debug),
                    None => self.names.local(reg),
                }
            })
            .collect::<Vec<_>>();
        let hidden = (first..first + 3).map(|reg| self.names.local(reg));
        let locals = hidden
            .collect::<Vec<_>>()
            .into_iter()
            .chain(names.iter().cloned())
            .map(|name| {
                Rc::new(Local {
                    name,
                    captured: Cell::new(false),
                    depth: self.depth + 1,
                    statement: None,
                    scope_end: None,
                })
            })
            .collect();
        let exit = if self.code.op(body.end) == Op::ForLoop {
            body.end + 1
        } else {
            body.end + 2
        };
        self.loops.push(Loop {
            // Nothing jumps back to the setup instruction.
            header: Some(body.start - 1),
            back: body.end,
            exit,
            depth: self.depth + 1,
            is_repeat: false,
            until: None,
        });
        let block = self.block(body, locals, &[exit])?;
        self.loops.pop();
        Ok((names, block))
    }
}

/// Turn a `do break end` at the end of a `repeat` body into `break`.
fn without_last_do(mut body: Block) -> Block {
    match body.0.pop() {
        Some(Stmt::Do(inner)) if matches!(inner.0.as_slice(), [Stmt::Break | Stmt::Return(_)]) => {
            body.0.extend(inner.0);
        }
        last => body.0.extend(last),
    }
    body
}
