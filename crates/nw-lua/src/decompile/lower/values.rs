//! Lowers `and`, `or` and comparisons whose value is kept.

use std::ops::Range;

use crate::{
    bytecode::SemanticOp as Op,
    decompile::ast::{BinOp, Expr},
};

use super::{
    hints::Hint,
    instructions::binary,
    regions::{ValueRegion, after_jump, jump_target},
    short_circuit::{Exit, Operand as Condition, boolean, reduce, select, truth},
    stack::{Capture, Machine, RESERVED, Slot, Step, Stop, Value, finish, retry},
};

/// State to return to when speculation fails.
pub(super) struct Mark {
    order: u32,
    speculation: Option<u32>,
    settled: u32,
    dropped_from: usize,
    /// The register `operands` start at.
    base: usize,
    operands: Vec<Slot>,
}

impl Machine<'_> {
    /// The value region starting at the test at `pc`, if it reads as an expression.
    pub(super) fn value_region(&mut self, pc: usize) -> Step<Option<ValueRegion>> {
        while let Some(region) = self.regions.at(pc) {
            if region.assigns_local(&self.code) && !self.is_local(region.reg) {
                let reg = region.reg;
                self.declare_through(pc, reg)?;
            }
            let Some(region) = self.regions.at(pc) else {
                break;
            };
            let is_statement = region.literals.is_none()
                && self.code.op(pc) == Op::Test
                && self.code.c(pc) == 0
                && self.code.target(pc + 1) == region.end
                && !self.is_operand_in_place(pc, region)
                && region.temporary_writes(&self.code).next().is_none();
            if !is_statement {
                return Ok(Some(region.clone()));
            }
            // `if x then x = y end` over `x = x and y`.
            self.regions.reject(pc);
        }
        Ok(None)
    }

    /// Return whether the register a region writes holds its first operand, which
    /// nothing else inside the region reads.
    fn is_operand_in_place(&self, pc: usize, region: &ValueRegion) -> bool {
        let reg = region.reg;
        if self.is_local(reg) || self.top() != reg + 1 {
            return false;
        }
        if region.assigns_local(&self.code) {
            return false;
        }
        let Some(slot) = self.pending.last() else {
            return false;
        };
        if !matches!(slot.value, Value::Expr(_) | Value::Table(_)) || slot.order <= self.settled {
            return false;
        }
        if self.has_scopes {
            return true;
        }
        let reads = self
            .flow
            .reads_from(&self.code, self.table, slot.after, reg);
        let is_inside = |read: &usize| *read != pc && (pc..region.end).contains(read);
        let is_captured_inside = (pc..region.end).any(|at| {
            self.code.op(at) == Op::Closure
                && self
                    .code
                    .captures(at)
                    .any(|capture| self.code.op(capture) == Op::Move && self.code.b(capture) == reg)
        });
        !reads.pcs.iter().any(is_inside) && !is_captured_inside
    }

    /// Lower the region whose first test is at `pc`, or give up on it.
    pub(super) fn select_value(&mut self, pc: usize, region: &ValueRegion) -> Step<usize> {
        let read_count = match self.code.op(pc) {
            Op::Jmp => 0,
            Op::Test | Op::TestSet => 1,
            _ => 2,
        };
        self.reserve(region.reg, pc)?;
        if self.is_local(region.reg) || region.reg < self.top() {
            let first = (self.code.op(pc) == Op::Test && self.code.a(pc) == region.reg)
                .then(|| self.code.previous(pc))
                .flatten();
            let mut writes = region.temporary_writes(&self.code).peekable();
            if writes.peek().is_some()
                && let Some(write) = first
                    .into_iter()
                    .chain(writes)
                    .find(|write| !self.hints.is_fresh(*write))
            {
                return retry(Hint::Fresh(write), pc, "a value goes to a local early");
            }
        }
        let operand_count = self.pending.len().min(read_count);
        let operands = self.pending[self.pending.len() - operand_count..].to_vec();
        let mark = self.speculate(operands);
        let mut is_last_operand = false;
        let selected = self
            .select_expression(region, &mut is_last_operand)
            .and_then(|value| {
                // Code after an operand in place skipped its register, so a local holds it.
                match self.slot(region.reg) {
                    Some(slot) if slot.order == RESERVED => Err(Stop::NotAnExpression),
                    _ => Ok(value),
                }
            });
        match selected {
            Ok(value) => {
                self.keep(mark);
                self.define(region.reg, Value::Expr(value), pc..region.end)
            }
            Err(Stop::NotAnExpression) => {
                self.roll_back(mark);
                if self.speculation.is_some() {
                    return Err(Stop::NotAnExpression);
                }
                // A local whose scope ended can still hold one of its temporaries.
                if region.is_expression(&self.code)
                    && let Some(write) = self.stale_write(region.end)
                    && self.is_local(self.code.a(write))
                {
                    return retry(
                        Hint::Fresh(write),
                        pc,
                        "a selected value is never completed",
                    );
                }
                if is_last_operand {
                    self.regions.reject_all(pc);
                } else {
                    self.regions.reject(pc);
                }
                Ok(pc)
            }
            Err(error) => Err(error),
        }
    }

    /// Lower the whole region. `is_last_operand` tells where a failure happened.
    fn select_expression(
        &mut self,
        region: &ValueRegion,
        is_last_operand: &mut bool,
    ) -> Step<Expr> {
        let mut operands = Vec::with_capacity(region.tests.len());
        let mut start = 0;
        for (index, test) in region.tests.iter().copied().enumerate() {
            let order = self.order;
            if index > 0 {
                self.evaluate(start..test)?;
            }
            operands.push(self.region_operand(region, test, start)?);
            if index > 0 && self.pending.last().is_some_and(|slot| slot.order > order) {
                return Err(Stop::NotAnExpression);
            }
            start = after_jump(&self.code, test);
            // Later operands cannot reach values computed before this one.
            self.settled = self.order;
        }

        let Some(last) = region.last.clone() else {
            let operands = self.reduce(operands, start);
            return select(operands, None).ok_or(Stop::NotAnExpression);
        };
        *is_last_operand = true;
        let value = self.evaluate_into(region.reg, last)?;
        *is_last_operand = false;
        let operands = self.reduce(operands, start);
        select(operands, Some(value)).ok_or(Stop::NotAnExpression)
    }

    fn reduce(&self, operands: Vec<Condition>, after: usize) -> Vec<Condition> {
        reduce(operands, after, |left, right| self.is_same(left, right))
    }

    fn region_operand(
        &mut self,
        region: &ValueRegion,
        test: usize,
        start: usize,
    ) -> Step<Condition> {
        let target = jump_target(&self.code, test);
        let is_kept = region.keeps_operand(&self.code, test);
        let is_in_place =
            is_kept && self.code.op(test) == Op::Test && self.is_operand_in_place(test, region);
        let is_literal = |offset| region.literals.is_some_and(|pc| target == pc + offset);
        let (value, when) = if self.code.op(test) == Op::Jmp {
            // `true or x` and `false and x` jump without a test.
            let is_true = is_literal(1);
            (if is_true { Expr::True } else { Expr::False }, is_true)
        } else if is_in_place && let Some(slot) = self.pending.pop() {
            (finish(test, slot.value)?, self.code.c(test) != 0)
        } else {
            self.test(test, Some(region.reg))?
        };
        let (value, exit) = if is_literal(1) {
            (boolean(truth(value, when)), Exit::True)
        } else if is_literal(0) {
            (boolean(truth(value, !when)), Exit::False)
        } else if is_kept {
            (value, if when { Exit::True } else { Exit::False })
        } else {
            (value, Exit::Jump { target, when })
        };
        Ok(Condition { start, value, exit })
    }

    /// Lower the code in `range`, which must do nothing but push values.
    fn evaluate(&mut self, range: Range<usize>) -> Step<()> {
        let mut pc = range.start;
        while pc < range.end {
            pc = self.step(pc, range.end)?;
        }
        if pc == range.end {
            Ok(())
        } else {
            Err(Stop::NotAnExpression)
        }
    }

    /// Lower the code in `range` and take the value it leaves in `reg`.
    fn evaluate_into(&mut self, reg: usize, range: Range<usize>) -> Step<Expr> {
        if range.is_empty() {
            if !self.is_local(reg) {
                self.declare_through(range.start, reg)?;
            }
            return self.read_local(range.start, reg);
        }
        let order = self.order;
        let outer = self.capture.replace(Capture {
            reg,
            end: range.end,
            value: None,
        });
        let result = self.evaluate(range.clone());
        let capture = std::mem::replace(&mut self.capture, outer);
        result?;
        let value = match capture.and_then(|capture| capture.value) {
            Some(value) => value,
            // Table constructors finish after their first write.
            None if self.top() == reg + 1 && !self.is_local(reg) => match self.pending.pop() {
                Some(slot) if slot.order > order => finish(range.start, slot.value)?,
                _ => return Err(Stop::NotAnExpression),
            },
            None => return Err(Stop::NotAnExpression),
        };
        if self.pending.last().is_some_and(|slot| slot.order > order) {
            return Err(Stop::NotAnExpression);
        }
        Ok(value)
    }

    // Speculation.

    /// Start treating code as an expression. `operands` are the slots on top of the
    /// stack it may consume.
    pub(super) fn speculate(&mut self, operands: Vec<Slot>) -> Mark {
        let mark = Mark {
            order: self.order,
            speculation: self.speculation,
            settled: self.settled,
            dropped_from: self.dropped_from,
            base: self.top() - operands.len(),
            operands,
        };
        if self.speculation.is_none() {
            self.speculation = Some(self.order);
            self.dropped_locals = None;
        }
        mark
    }

    pub(super) fn keep(&mut self, mark: Mark) {
        self.settled = mark.settled;
        self.speculation = mark.speculation;
    }

    pub(super) fn roll_back(&mut self, mark: Mark) {
        self.settled = mark.settled;
        self.speculation = mark.speculation;
        if self.speculation.is_some() {
            // The code around this fails as a whole and restores its own state.
            return;
        }
        let lowest_operand = mark.operands.first().map_or(u32::MAX, |slot| slot.order);
        self.dropped_from = mark.dropped_from;
        if let Some(locals) = self.dropped_locals.take() {
            self.locals = locals;
        }
        let mut reg = self.locals.len();
        self.pending.retain(|slot| {
            reg += 1;
            let is_older = slot.order <= mark.order && slot.order < lowest_operand;
            is_older && (slot.order != RESERVED || reg <= mark.base)
        });
        // An operand may have been declared as a local on the way.
        let missing = mark
            .operands
            .into_iter()
            .filter(|slot| slot.order > self.newest_declared)
            .collect::<Vec<_>>();
        self.pending.extend(missing);
    }

    pub(super) fn expect_nothing_after(&self, mark: &Mark) -> Step<()> {
        if self
            .pending
            .last()
            .is_some_and(|slot| slot.order > mark.order)
        {
            Err(Stop::NotAnExpression)
        } else {
            Ok(())
        }
    }
}

/// `cond and nil or value`, which evaluates `cond` for its effects only.
pub(super) fn and_nil_or(cond: Expr, value: Expr) -> Expr {
    binary(BinOp::Or, binary(BinOp::And, cond, Expr::Nil), value)
}
