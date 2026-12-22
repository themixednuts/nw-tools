//! Runs blocks and lowers jumps and tests to `if`, `break` and conditions.

use std::{ops::Range, rc::Rc};

use crate::{
    bytecode::SemanticOp as Op,
    decompile::ast::{BinOp, Block, Expr, Stmt},
};

use super::{
    MAX_DEPTH,
    flow::writes,
    hints::Hint,
    instructions::binary,
    regions::{after_jump, ends_statement, jump_target},
    short_circuit::{Exit, Operand as Condition, negate, reduce, truth},
    stack::{Local, Machine, Operand, Slot, Step, Stop, Value, retry, unsupported},
    too_deep,
    values::and_nil_or,
};

/// A block being lowered.
#[derive(Debug)]
pub(super) struct Frame {
    pub(super) end: usize,
    /// Where the last statement with nothing on the stack before it starts.
    pub(super) statement: usize,
}

/// Where a test goes when its condition does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    At(usize),
    Break,
}

/// A run of conditions and the pc after each one's jump.
type Conditions = Vec<(Condition, usize)>;

impl Machine<'_> {
    /// Lower `range` as the statements of one block. Control leaves it for `exits`.
    pub(super) fn block(
        &mut self,
        range: Range<usize>,
        locals: Vec<Rc<Local>>,
        exits: &[usize],
    ) -> Step<Block> {
        self.block_with(locals, exits, |machine| machine.run(range))
    }

    pub(super) fn block_with(
        &mut self,
        locals: Vec<Rc<Local>>,
        exits: &[usize],
        lower: impl FnOnce(&mut Self) -> Step<()>,
    ) -> Step<Block> {
        if self.depth == MAX_DEPTH {
            return Err(too_deep().into());
        }
        let outer_locals = self.locals.clone();
        let outer_declared = self.declared;
        let outer_statements = std::mem::take(&mut self.statements);
        let outer_dropped_from = std::mem::replace(&mut self.dropped_from, usize::MAX);
        self.declared += locals.len();
        self.locals.extend(locals);
        self.depth += 1;
        lower(self)?;
        self.depth -= 1;
        // A register this block took over must not carry a value out of it.
        let own = outer_locals.len().min(self.dropped_from);
        for exit in exits {
            if (own..usize::from(self.proto.max_stack)).any(|reg| self.flow.is_live(*exit, reg)) {
                return unsupported(*exit, "a value leaves the block of its local");
            }
        }
        self.dropped_from = outer_dropped_from.min(self.dropped_from);
        self.locals = outer_locals;
        self.declared = outer_declared;
        Ok(self.take_block(outer_statements))
    }

    /// Lower the statements in `range` into the current block.
    pub(super) fn run(&mut self, range: Range<usize>) -> Step<()> {
        self.frames.push(Frame {
            end: range.end,
            statement: range.start,
        });
        self.run_statements(range)?;
        self.frames.pop();
        Ok(())
    }

    fn run_statements(&mut self, range: Range<usize>) -> Step<()> {
        let mut pc = range.start;
        while pc < range.end {
            if !self.code.is_reachable(pc) {
                // The end of a loop jumps past a `break` that follows it.
                let is_break = self.code.is_plain_jump(pc)
                    && self.leaves_loop(self.code.target(pc))
                    && !matches!(self.statements.last(), Some(Stmt::Return(_) | Stmt::Break));
                if is_break {
                    self.declare_all(pc)?;
                    self.statements.push(Stmt::Break);
                }
                pc = self.code.next(pc);
                continue;
            }
            if let Some(Stmt::Return(_) | Stmt::Break) = self.statements.last() {
                // Lua only allows these at the end of a block.
                let last = self.statements.pop().into_iter().collect();
                self.statements.push(Stmt::Do(Block::new(last)));
            }
            self.sync_scopes(pc)?;
            if self.starts_statement()
                && let Some(frame) = self.frames.last_mut()
            {
                frame.statement = pc;
            }
            pc = self.step(pc, range.end)?;
        }
        if pc != range.end {
            return unsupported(pc, "code runs past the end of its block");
        }
        self.start_scopes(pc, |local| local.end == pc)?;
        self.declare_all(pc)
    }

    /// Return whether the current block ends with a `CLOSE` of `reg`, which means its
    /// local belongs to the block, and the one in `reg` does not.
    pub(super) fn is_closed_by_block(&self, reg: usize) -> bool {
        let closes = |frame: &Frame| {
            self.code
                .previous(frame.end)
                .is_some_and(|pc| self.code.op(pc) == Op::Close && self.code.a(pc) <= reg)
        };
        self.locals
            .get(reg)
            .is_some_and(|local| !self.has_scopes && local.depth < self.depth)
            && self.frames.last().is_some_and(closes)
    }

    /// Return whether nothing on the stack waits for the code that follows.
    fn starts_statement(&self) -> bool {
        let first = self.locals.len();
        self.pending.iter().enumerate().all(|(index, slot)| {
            matches!(slot.value, Value::Expr(_) | Value::Table(_) | Value::Unset)
                && !self.is_temporary(first + index)
        })
    }

    /// Lower what starts at `pc` and return the pc after it.
    pub(super) fn step(&mut self, pc: usize, end: usize) -> Step<usize> {
        self.expect_no_local(pc)?;
        if let Some(exit) = self.once_loop_at(pc) {
            self.begin_statement()?;
            return self.once_loop(pc, exit);
        }
        if let Some(back) = self.loop_at(pc) {
            self.begin_statement()?;
            return self.loop_statement(pc, back);
        }
        if self.code.is_test(pc) || self.regions.at(pc).is_some() {
            if let Some(region) = self.value_region(pc)? {
                return self.select_value(pc, &region);
            }
            let holds_method = self
                .pending
                .iter()
                .any(|slot| matches!(slot.value, Value::Receiver));
            if self.code.target(pc + 1) == pc + 2 && (holds_method || self.speculation.is_some()) {
                return self.discarded_condition(pc, end);
            }
            self.begin_statement()?;
            return self.branch(pc, end);
        }
        match self.code.op(pc) {
            Op::Jmp if self.code.is_false_test(pc) => {
                self.begin_statement()?;
                self.branch(pc, end)
            }
            Op::Jmp => {
                self.begin_statement()?;
                self.jump(pc, end)
            }
            Op::ForPrep => {
                self.begin_statement()?;
                self.numeric_for(pc)
            }
            Op::Close => {
                self.begin_statement()?;
                self.close(pc, end)
            }
            _ => self.instruction(pc),
        }
    }

    fn close(&mut self, pc: usize, end: usize) -> Step<usize> {
        self.declare_all(pc)?;
        let next = self.code.next(pc);
        let first = self.code.a(pc);
        // At the end of a block, or before a `break`, the block itself ends the scope.
        if next != end && !self.code.is_plain_jump(next) {
            self.end_own_scope(pc, first)?;
        }
        Ok(next)
    }

    /// End the scope of the locals from `reg` up, if they belong to this block.
    fn end_own_scope(&mut self, pc: usize, reg: usize) -> Step<()> {
        match self.locals.get(reg) {
            Some(local) if local.depth == self.depth => self.end_scope(pc, reg),
            _ => Ok(()),
        }
    }

    fn jump(&mut self, pc: usize, end: usize) -> Step<usize> {
        let target = self.code.target(pc);
        if target > pc
            && self.code.op(target) == Op::TForLoop
            && self.code.target(target + 1) == pc + 1
        {
            return self.generic_for(pc, target);
        }
        self.declare_all(pc)?;
        let is_dead = |mut range: Range<usize>| range.all(|pc| !self.code.is_reachable(pc));
        if (pc + 1..=end).contains(&target) && is_dead(pc + 1..target) {
            // The block a `break` left was not one after all.
            if target != end
                && let Some(close) = self.code.previous(pc)
                && self.code.op(close) == Op::Close
            {
                self.end_own_scope(pc, self.code.a(close))?;
            }
            return Ok(target);
        }
        if !self.is_repeat_body() && self.is_same(target, end) && is_dead(pc + 1..end) {
            return Ok(end);
        }
        if self.leaves_loop(target) {
            self.statements.push(Stmt::Break);
            return Ok(self.code.next(pc));
        }
        self.leave(pc, target, format!("jump to pc {target} fits no statement"))
    }

    /// The first write in the condition before `pc` that was read as assigning to a
    /// local, though only that condition reads it.
    pub(super) fn stale_write(&self, pc: usize) -> Option<usize> {
        let code = &self.code;
        std::iter::successors(code.previous(pc), |pc| code.previous(*pc))
            .take_while(|pc| {
                let is_jump = code.is_plain_jump(*pc) && !code.is_literal(pc + 1);
                !ends_statement(code, *pc) && !is_jump
            })
            .filter(|write| {
                let written = writes(code, *write);
                let reads =
                    self.flow
                        .reads_from(code, self.table, code.next(*write), written.start);
                // An operand like `a.b` is computed in the register of its first part.
                let is_operand = matches!(reads.pcs.as_slice(), [read] if *read <= pc
                    && (code.is_test(*read) || writes(code, *read) == written));
                is_operand
                    && !reads.captured
                    && written.len() == 1
                    // Copying a temporary down only assigns to a local.
                    && code.op(*write) != Op::Move
                    && !code.is_test(*write)
                    && !self.hints.is_fresh(*write)
            })
            .last()
    }

    /// Fail because the jump at `pc` goes to `target`, outside its block.
    fn leave<T>(&self, pc: usize, target: usize, message: impl std::fmt::Display) -> Step<T> {
        let closes_inner = target > pc
            && !self.code.is_plain_jump(target - 1)
            && self.code.op(target - 1) == Op::Jmp
            && self.loops.last().is_some_and(|current| {
                current.header == Some(self.code.target(target - 1)) && target < current.exit
            });
        if let Some(write) = self.stale_write(pc) {
            return retry(Hint::Fresh(write), pc, message);
        }
        if closes_inner {
            return retry(Hint::InnerRepeat(target - 1), pc, message);
        }
        let around = self.frames.iter().rev().find(|frame| target <= frame.end);
        match around {
            Some(frame) if target > pc => {
                let start = frame.statement;
                let hint = Hint::Once { start, end: target };
                retry(hint, pc, message)
            }
            _ => unsupported(pc, message),
        }
    }

    pub(super) fn is_same(&self, left: usize, right: usize) -> bool {
        left == right || self.code.resolve(left) == self.code.resolve(right)
    }

    /// Declare the registers that code before `pc` must leave for `pc` to read.
    ///
    /// Each arm of an `if` writes such a register, so its local starts before it.
    pub(super) fn declare_live(&mut self, pc: usize, at: usize) -> Step<()> {
        self.declare_all(at)?;
        let registers = usize::from(self.proto.max_stack);
        let Some(last) = (self.top()..registers)
            .rev()
            .find(|reg| self.flow.is_live(pc, *reg))
        else {
            return Ok(());
        };
        while self.top() <= last {
            self.expect_unwritten(at, self.top())?;
            self.push(Value::Unset, at);
        }
        self.declare_all(at)
    }

    /// Lower the test at `pc`, whose operands are on the stack, as an `if`, a `break`
    /// or the end of a `repeat`.
    fn branch(&mut self, pc: usize, end: usize) -> Step<usize> {
        let first = self.condition(pc, pc)?;
        self.declare_all(pc)?;
        let conditions = self.conditions(Some(first), after_jump(&self.code, pc), end)?;

        if let Some(current) = self.loops.last()
            && current.is_repeat
            && current.depth == self.depth
        {
            let (header, exit) = (current.header, current.exit);
            let until = self.longest(&conditions, |machine, target, after| {
                let repeats = header.is_some_and(|header| machine.is_same(target, header));
                (after == exit && repeats).then_some(())
            });
            if let Some((cond, (), after)) = until {
                if let Some(current) = self.loops.last_mut() {
                    current.until = Some(cond);
                }
                return Ok(after);
            }
        }

        let found = self.longest(&conditions, |machine, target, after| {
            machine.join(after, end, target)
        });
        let Some((cond, join, after)) = found else {
            return self.misplaced_test(pc);
        };
        match join {
            Join::Break => {
                self.statements.push(Stmt::If {
                    arms: vec![(negate(cond), Block::new(vec![Stmt::Break]))],
                    else_: None,
                });
                Ok(after)
            }
            Join::At(join) => self.if_statement(cond, after, join, end),
        }
    }

    /// Fail because the test at `pc` starts no statement.
    fn misplaced_test<T>(&self, pc: usize) -> Step<T> {
        let code = &self.code;
        let target = jump_target(code, pc);
        let message = format!("test jumps to pc {target}, outside its block");
        // The tests that can belong to the same condition.
        let mut tests = vec![pc];
        let mut operand = after_jump(code, pc);
        for next in std::iter::successors(Some(operand), |pc| Some(code.next(*pc))) {
            let is_local = code.op(next) == Op::LoadNil;
            if ends_statement(code, next) || code.is_plain_jump(next) || is_local {
                break;
            }
            if code.is_test(next) {
                if self.flow.uses_new_local(code, self.table, operand..next) {
                    break;
                }
                tests.push(next);
                operand = after_jump(code, next);
            }
        }
        if let Some(last) = tests.last()
            && let Some(write) = self.stale_write(after_jump(code, *last))
        {
            return retry(Hint::Fresh(write), pc, message);
        }
        if target <= pc {
            // The condition can have more tests that go back there.
            let last = tests.iter().rfind(|pc| jump_target(code, **pc) == target);
            let back = after_jump(code, *last.unwrap_or(&pc)) - 1;
            return retry(Hint::InnerRepeat(back), pc, message);
        }
        self.leave(pc, target, message)
    }

    fn join(&self, after: usize, end: usize, target: usize) -> Option<Join> {
        if self.is_repeat_body() && self.leaves_loop(target) {
            return Some(Join::Break);
        }
        if (after..=end).contains(&target) {
            return Some(Join::At(target));
        }
        if self.is_same(target, end) {
            return Some(Join::At(end));
        }
        self.leaves_loop(target).then_some(Join::Break)
    }

    fn if_statement(&mut self, cond: Expr, start: usize, join: usize, end: usize) -> Step<usize> {
        let (then_end, else_end) = self.else_branch(start, join, end);
        self.declare_live(else_end, start)?;
        let then = self.block(start..then_end, Vec::new(), &[else_end])?;
        let otherwise = self.block(join..else_end, Vec::new(), &[else_end])?;
        self.statements.push(if_else(cond, then, otherwise));
        Ok(else_end)
    }

    /// The end of the `then` block and of the `else` block of an `if` whose condition
    /// jumps to `join` when it fails.
    fn else_branch(&self, start: usize, join: usize, end: usize) -> (usize, usize) {
        let is_skip = |pc: &usize| *pc >= start && self.code.is_plain_jump(*pc);
        let before = |pc: usize| pc.checked_sub(1).filter(is_skip);
        // `elseif false` is a jump that swallows the one from the condition before it.
        let dead = (start..join)
            .rev()
            .take_while(|pc| !self.code.is_reachable(*pc))
            .last()
            .filter(|pc| self.code.is_plain_jump(*pc) && self.is_same(*pc, join));
        let Some(skip) = before(join).or_else(|| before(dead?)) else {
            return (join, join);
        };
        let target = self.code.target(skip);
        if self.is_repeat_body() && self.leaves_loop(target) {
            return (join, join);
        }
        if (join..=end).contains(&target) {
            (skip, target)
        } else if self.is_same(target, end) && !self.is_inner_loop_end(skip, start) {
            (skip, end)
        } else {
            (join, join)
        }
    }

    /// Return whether the jump at `pc` closes a loop that starts at or after `start`.
    fn is_inner_loop_end(&self, pc: usize, start: usize) -> bool {
        (start..=pc).contains(&self.code.target(pc))
    }

    /// Find the longest run of conditions that is one condition with a target `accept`
    /// takes. Returns the condition for falling through and the pc it falls to.
    pub(super) fn longest<T>(
        &self,
        conditions: &[(Condition, usize)],
        accept: impl Fn(&Self, usize, usize) -> Option<T>,
    ) -> Option<(Expr, T, usize)> {
        (1..=conditions.len()).rev().find_map(|count| {
            let run = &conditions[..count];
            let after = run.last()?.1;
            let operands = run.iter().map(|(operand, _)| operand.clone()).collect();
            let mut reduced = reduce(operands, after, |left, right| self.is_same(left, right));
            let operand = reduced.pop().filter(|_| reduced.is_empty())?;
            let Exit::Jump { target, when } = operand.exit else {
                return None;
            };
            let accepted = accept(self, target, after)?;
            Some((truth(operand.value, !when), accepted, after))
        })
    }

    /// Collect the tests from `pc` that nothing but expressions separates.
    pub(super) fn conditions(
        &mut self,
        first: Option<Condition>,
        pc: usize,
        end: usize,
    ) -> Step<Conditions> {
        let mut conditions = first
            .into_iter()
            .map(|condition| (condition, pc))
            .collect::<Conditions>();
        let mut start = pc;
        while start < end {
            let is_header = !conditions.is_empty() && self.loop_at(start).is_some();
            if is_header {
                break;
            }
            let mark = self.speculate(Vec::new());
            let condition = self
                .evaluate_to_test(start, end)
                .and_then(|test| Ok((self.condition(test, start)?, after_jump(&self.code, test))))
                .and_then(|condition| {
                    self.expect_nothing_after(&mark)?;
                    Ok(condition)
                });
            match condition {
                Ok(condition) => {
                    self.keep(mark);
                    start = condition.1;
                    conditions.push(condition);
                }
                Err(Stop::NotAnExpression) => {
                    self.roll_back(mark);
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(conditions)
    }

    /// Lower expression code from `pc` up to a test that belongs to no expression.
    fn evaluate_to_test(&mut self, pc: usize, end: usize) -> Step<usize> {
        let mut pc = pc;
        while pc < end {
            if self.code.is_false_test(pc)
                || self.code.is_test(pc) && self.value_region(pc)?.is_none()
            {
                return Ok(pc);
            }
            pc = self.step(pc, end)?;
        }
        Err(Stop::NotAnExpression)
    }

    /// Take the operands of the test at `pc` off the stack.
    fn condition(&mut self, pc: usize, start: usize) -> Step<Condition> {
        if self.code.op(pc) == Op::TestSet {
            let message = "a selected value is never completed";
            return match self.stale_write(self.code.target(pc + 1)) {
                Some(write) => retry(Hint::Fresh(write), pc, message),
                None => unsupported(pc, message),
            };
        }
        let (value, when) = self.test(pc, None)?;
        Ok(Condition {
            start,
            value,
            exit: Exit::Jump {
                target: jump_target(&self.code, pc),
                when,
            },
        })
    }

    /// The condition the test at `pc` checks, and the truth that takes its jump.
    ///
    /// `dest` is the register the surrounding expression ends in, if any.
    pub(super) fn test(&mut self, pc: usize, dest: Option<usize>) -> Step<(Expr, bool)> {
        self.expect_no_local(pc)?;
        let code = Rc::clone(&self.code);
        let (a, b, c) = (code.a(pc), code.b(pc), code.c(pc));
        let op = match code.op(pc) {
            Op::Jmp if code.is_false_test(pc) => return Ok((Expr::False, false)),
            Op::Test => {
                let [value] = self.take(pc, [Operand::Reg(a)], dest)?;
                return Ok((value, c != 0));
            }
            Op::TestSet => {
                let [value] = self.take(pc, [Operand::Reg(b)], dest)?;
                return Ok((value, c != 0));
            }
            Op::Eq => BinOp::Eq,
            Op::Lt => BinOp::Lt,
            Op::Le => BinOp::Le,
            other => return unsupported(pc, format!("{other:?} is not a test")),
        };
        let (left, right) = (self.operand(b), self.operand(c));
        // `luac` compiles `a > b` as `b < a` after evaluating `a`.
        let is_reversed = op != BinOp::Eq
            && match (left, right) {
                (Operand::Constant(_), Operand::Reg(_)) => true,
                (Operand::Reg(left), Operand::Reg(right)) => left > right && !self.is_local(right),
                _ => false,
            };
        let operands = if is_reversed {
            [right, left]
        } else {
            [left, right]
        };
        let [lhs, rhs] = self.take(pc, operands, dest)?;
        let value = match (is_reversed, left, right) {
            // `a` was a local after all, which says nothing about the order.
            (true, Operand::Reg(_), Operand::Reg(right)) if self.is_local(right) => {
                binary(op, rhs, lhs)
            }
            (true, ..) if op == BinOp::Lt => binary(BinOp::Gt, lhs, rhs),
            (true, ..) => binary(BinOp::Ge, lhs, rhs),
            (false, ..) => binary(op, lhs, rhs),
        };
        Ok((value, a != 0))
    }

    // Short-circuit values.

    /// Lower the test at `pc`, which jumps to the next instruction either way, as the
    /// `x and nil` of `x and nil or y`.
    fn discarded_condition(&mut self, pc: usize, end: usize) -> Step<usize> {
        let (cond, _) = self.test(pc, None)?;
        let after = pc + 2;
        if after < end && writes(&self.code, after).is_empty() {
            // The value is a constant operand of the next instruction.
            self.discarded = Some(cond);
            let next = self.step(after, end)?;
            return match self.discarded.take() {
                None => Ok(next),
                Some(_) => unsupported(pc, "test decides nothing"),
            };
        }
        let order = self.order;
        let next = self.step(after, end)?;
        match self.pending.last_mut() {
            Some(Slot {
                value: Value::Expr(value),
                order: created,
                ..
            }) if *created == order + 1 => {
                let kept = std::mem::replace(value, Expr::Nil);
                *value = and_nil_or(cond, kept);
                Ok(next)
            }
            _ => unsupported(pc, "test decides nothing"),
        }
    }
}

/// Build an `if`, folding an `else` that holds only another `if` into `elseif`.
fn if_else(cond: Expr, then: Block, otherwise: Block) -> Stmt {
    if otherwise.0.is_empty() {
        return Stmt::If {
            arms: vec![(cond, then)],
            else_: None,
        };
    }
    if then.0.is_empty() {
        return if_else(negate(cond), otherwise, then);
    }
    let mut arms = vec![(cond, then)];
    let mut statements = otherwise.0;
    let else_ = match statements.pop() {
        Some(Stmt::If {
            arms: nested,
            else_,
        }) if statements.is_empty() => {
            arms.extend(nested);
            else_
        }
        last => {
            statements.extend(last);
            Some(Block::new(statements))
        }
    };
    Stmt::If { arms, else_ }
}
