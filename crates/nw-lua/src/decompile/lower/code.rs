//! Decoded instructions of one prototype, with the jump facts structuring needs.

use std::collections::BTreeMap;

use crate::{
    LuaError,
    bytecode::{Instruction, OpcodeTable, SemanticOp as Op},
    chunk::{Constant, Proto},
};

use super::{IS_VARARG, NEEDS_ARG, flow::writes};

/// Decoded, bounds-checked code of one prototype.
///
/// A `CLOSURE`'s capture pseudo-instructions and a `SETLIST`'s extra count word are
/// data that belongs to the instruction before them; [`Code::next`] steps over them.
#[derive(Debug)]
pub(super) struct Code {
    instructions: Vec<Instruction>,
    is_data: Vec<bool>,
    reachable: Vec<bool>,
    is_target: Vec<bool>,
    /// Destinations of `JMP`, `FORPREP` and `FORLOOP`.
    targets: Vec<usize>,
    /// `JMP`s that stand for a condition that is always `false`.
    is_false_test: Vec<bool>,
    /// For a `RETURN`, or a `JMP` that leaves or repeats a loop, the statements after
    /// it that never run.
    disabled_after: Vec<Option<usize>>,
    /// Jumps back to each loop header, in code order.
    back_jumps: BTreeMap<usize, Vec<usize>>,
    /// `SETTABLE`s that write to the table a `NEWTABLE` just made.
    fills_constructor: Vec<bool>,
}

impl Code {
    pub(super) fn new(proto: &Proto, table: &OpcodeTable) -> Result<Self, LuaError> {
        let instructions = proto
            .code
            .iter()
            .map(|raw| table.decode(*raw))
            .collect::<Vec<_>>();
        let mut code = Self {
            is_data: vec![false; instructions.len()],
            reachable: vec![false; instructions.len()],
            is_target: vec![false; instructions.len()],
            targets: instructions
                .iter()
                .enumerate()
                .map(|(pc, instruction)| jump_destination(pc, instruction.sbx))
                .collect(),
            is_false_test: vec![false; instructions.len()],
            disabled_after: vec![None; instructions.len()],
            back_jumps: BTreeMap::new(),
            fills_constructor: vec![false; instructions.len()],
            instructions,
        };
        code.mark_data(proto)?;
        code.check(proto)?;
        code.mark_constructors();
        code.mark_reachable();
        while code.find_disabled_code() {
            code.mark_reachable();
        }
        code.mark_jumps();
        Ok(code)
    }

    pub(super) fn len(&self) -> usize {
        self.instructions.len()
    }

    pub(super) fn op(&self, pc: usize) -> Op {
        self.instructions[pc].op
    }

    pub(super) fn a(&self, pc: usize) -> usize {
        operand(self.instructions[pc].a)
    }

    pub(super) fn b(&self, pc: usize) -> usize {
        operand(self.instructions[pc].b)
    }

    pub(super) fn c(&self, pc: usize) -> usize {
        operand(self.instructions[pc].c)
    }

    pub(super) fn bx(&self, pc: usize) -> usize {
        operand(self.instructions[pc].bx)
    }

    /// The pc of the instruction before `pc`.
    pub(super) fn previous(&self, pc: usize) -> Option<usize> {
        (0..pc).rev().find(|pc| !self.is_data[*pc])
    }

    /// The pc of the instruction after `pc`.
    pub(super) fn next(&self, pc: usize) -> usize {
        let mut next = pc + 1;
        while self.is_data.get(next).copied().unwrap_or(false) {
            next += 1;
        }
        next
    }

    /// The pcs of the capture pseudo-instructions after a `CLOSURE`.
    pub(super) fn captures(&self, pc: usize) -> std::ops::Range<usize> {
        pc + 1..self.next(pc)
    }

    pub(super) fn is_reachable(&self, pc: usize) -> bool {
        self.reachable[pc]
    }

    /// Return whether a reachable jump lands on `pc`.
    pub(super) fn is_target(&self, pc: usize) -> bool {
        self.is_target[pc]
    }

    /// Return whether `pc` is a comparison or truth test, which owns the `JMP` after it.
    pub(super) fn is_test(&self, pc: usize) -> bool {
        !self.is_data[pc]
            && matches!(
                self.op(pc),
                Op::Eq | Op::Lt | Op::Le | Op::Test | Op::TestSet
            )
    }

    /// Return whether `pc` is a `JMP` the compiler emitted on its own, not a test's.
    pub(super) fn is_plain_jump(&self, pc: usize) -> bool {
        !self.is_data[pc]
            && self.op(pc) == Op::Jmp
            && !self.is_false_test[pc]
            && !(pc > 0 && (self.is_test(pc - 1) || self.is_generic_for_test(pc - 1)))
    }

    fn is_generic_for_test(&self, pc: usize) -> bool {
        !self.is_data[pc] && self.op(pc) == Op::TForLoop
    }

    /// The destination of the `JMP`, `FORPREP` or `FORLOOP` at `pc`.
    pub(super) fn target(&self, pc: usize) -> usize {
        self.targets[pc]
    }

    /// Return whether the `JMP` at `pc` is all that is left of a `false` condition.
    pub(super) fn is_false_test(&self, pc: usize) -> bool {
        self.is_false_test[pc]
    }

    /// Where control ends up from `pc` once plain jumps are followed.
    ///
    /// `luac` retargets a jump that lands on another jump, so two spellings of one
    /// destination are equal only after following them.
    pub(super) fn resolve(&self, pc: usize) -> usize {
        let mut current = pc;
        for _ in 0..self.len() {
            if current >= self.len()
                || !(self.is_plain_jump(current) || self.is_false_test[current])
            {
                break;
            }
            current = self.target(current);
        }
        current
    }

    /// The jumps that close `while` and `repeat` loops starting at `pc`, in code order.
    pub(super) fn back_jumps(&self, pc: usize) -> &[usize] {
        self.back_jumps.get(&pc).map_or(&[], Vec::as_slice)
    }

    /// Successor pcs of the instruction at `pc`.
    pub(super) fn successors(&self, pc: usize) -> [Option<usize>; 2] {
        match self.op(pc) {
            Op::Jmp if self.is_false_test[pc] => [Some(pc + 1), Some(self.target(pc))],
            Op::Jmp | Op::ForPrep => [Some(self.target(pc)), self.disabled_after[pc]],
            Op::ForLoop => [Some(pc + 1), Some(self.target(pc))],
            Op::Eq | Op::Lt | Op::Le | Op::Test | Op::TestSet | Op::TForLoop => {
                [Some(pc + 1), Some(pc + 2)]
            }
            Op::LoadBool if self.c(pc) != 0 => [Some(pc + 2), None],
            Op::Return => [None, self.disabled_after[pc]],
            _ => [Some(self.next(pc)), None],
        }
    }

    fn mark_data(&mut self, proto: &Proto) -> Result<(), LuaError> {
        let mut pc = 0;
        while pc < self.len() {
            let words = match self.op(pc) {
                Op::Closure => {
                    let child = proto.protos.get(self.bx(pc)).ok_or_else(|| {
                        malformed(pc, format!("closure prototype {} is missing", self.bx(pc)))
                    })?;
                    usize::from(child.nups)
                }
                Op::SetList if self.c(pc) == 0 => 1,
                _ => 0,
            };
            if pc + words >= self.len() {
                return Err(malformed(pc, "instruction runs past the end of the code"));
            }
            self.is_data[pc + 1..=pc + words].fill(true);
            pc += words + 1;
        }
        Ok(())
    }

    fn check(&self, proto: &Proto) -> Result<(), LuaError> {
        let Some(last) = self.len().checked_sub(1) else {
            return Err(LuaError::Malformed("function has no code".to_string()));
        };
        if self.is_data[last] || self.op(last) != Op::Return {
            return Err(malformed(last, "function does not end with RETURN"));
        }
        for pc in (0..self.len()).filter(|pc| !self.is_data[*pc]) {
            let next_is = |op| self.op(pc + 1) == op && !self.is_data[pc + 1];
            match self.op(pc) {
                Op::Jmp | Op::ForPrep | Op::ForLoop => {
                    let target = self.target(pc);
                    if target >= self.len() || self.is_data[target] {
                        return Err(malformed(pc, "jump leaves the function"));
                    }
                }
                Op::Eq | Op::Lt | Op::Le | Op::Test | Op::TestSet | Op::TForLoop => {
                    if !next_is(Op::Jmp) {
                        return Err(malformed(pc, "test is not followed by a jump"));
                    }
                }
                Op::LoadBool if self.c(pc) != 0 && !next_is(Op::LoadBool) => {
                    return Err(malformed(pc, "LOADBOOL skips a non-LOADBOOL"));
                }
                Op::Return => {}
                Op::Move
                | Op::LoadK
                | Op::LoadBool
                | Op::LoadNil
                | Op::GetUpval
                | Op::GetGlobal
                | Op::GetTable
                | Op::SetGlobal
                | Op::SetUpval
                | Op::SetTable
                | Op::NewTable
                | Op::SelfOp
                | Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Pow
                | Op::Unm
                | Op::Not
                | Op::Len
                | Op::Concat
                | Op::Call
                | Op::TailCall
                | Op::SetList
                | Op::Close
                | Op::Closure
                | Op::VarArg => {}
                other => {
                    return Err(malformed(pc, format!("{other:?} is not a Lua 5.1 opcode")));
                }
            }
            if matches!(self.op(pc), Op::LoadK | Op::GetGlobal | Op::SetGlobal)
                && self.bx(pc) >= proto.constants.len()
            {
                return Err(malformed(pc, "constant index is out of range"));
            }
            if matches!(self.op(pc), Op::GetGlobal | Op::SetGlobal)
                && !matches!(proto.constants[self.bx(pc)], Constant::Str(_))
            {
                return Err(malformed(pc, "global name is not a string"));
            }
            self.check_operands(proto, pc)?;
        }
        Ok(())
    }

    /// Reject operands `luac` never writes.
    ///
    /// Source cannot say what they do, so reading past them would change behavior.
    fn check_operands(&self, proto: &Proto, pc: usize) -> Result<(), LuaError> {
        let (a, b, c) = (self.a(pc), self.b(pc), self.c(pc));
        let is_last = pc + 1 == self.len();
        let is_valid = match self.op(pc) {
            Op::Eq | Op::Lt | Op::Le => a <= 1,
            Op::Test | Op::TestSet => c <= 1,
            Op::LoadNil => a <= b,
            Op::Concat => b < c,
            Op::TForLoop => c > 0,
            Op::VarArg => proto.is_vararg & IS_VARARG != 0 && proto.is_vararg & NEEDS_ARG == 0,
            Op::TailCall => {
                let next = pc + 1;
                c == 0 && self.op(next) == Op::Return && (self.a(next), self.b(next)) == (a, 0)
            }
            // The RETURN that `luac` ends every function with.
            Op::Return if is_last => b == 1,
            _ => true,
        };
        if !is_valid {
            return Err(malformed(pc, "operands fit no Lua 5.1 source"));
        }
        if writes(self, pc).end > usize::from(proto.max_stack) {
            return Err(malformed(pc, "register is past the end of the stack"));
        }
        Ok(())
    }

    fn mark_constructors(&mut self) {
        let mut holds_new_table = [false; 256];
        for pc in 0..self.len() {
            if self.is_data[pc] {
                continue;
            }
            let op = self.op(pc);
            if op == Op::SetTable {
                self.fills_constructor[pc] =
                    holds_new_table.get(self.a(pc)).copied().unwrap_or(false);
            }
            for reg in writes(self, pc) {
                if let Some(holds) = holds_new_table.get_mut(reg) {
                    *holds = op == Op::NewTable;
                }
            }
        }
    }

    /// Return whether the `SETTABLE` at `pc` writes to the table a `NEWTABLE` just made.
    pub(super) fn fills_constructor(&self, pc: usize) -> bool {
        self.fills_constructor[pc]
    }

    fn mark_reachable(&mut self) {
        self.reachable.fill(false);
        let mut pending = vec![0];
        while let Some(pc) = pending.pop() {
            if pc >= self.len() || std::mem::replace(&mut self.reachable[pc], true) {
                continue;
            }
            pending.extend(self.successors(pc).into_iter().flatten());
        }
    }

    /// Find code its author disabled, which `luac` compiles all the same.
    ///
    /// `if false then ... end` leaves a plain jump over the block. Returns whether more
    /// code became reachable.
    fn find_disabled_code(&mut self) -> bool {
        for pc in 0..self.len() {
            let target = self.targets[pc];
            if self.disabled_after[pc].is_none()
                && let Some(disabled) = self.statements_after(pc)
            {
                self.disabled_after[pc] = Some(disabled);
                return true;
            }
            if !self.is_plain_jump(pc)
                || target <= pc + 1
                || !(pc + 1..target).all(|pc| !self.reachable[pc])
                || !self.is_statement_code(pc + 1)
                || self.is_literal(target)
            {
                continue;
            }
            // `elseif false` is reached by nothing but the condition before it, and
            // `if false` after a loop by nothing but the jumps out of the loop.
            let is_elseif = !self.reachable[pc];
            if is_elseif && (pc == 0 || !self.is_plain_jump(pc - 1)) {
                continue;
            }
            if is_elseif && self.targets[pc - 1] < pc {
                let mut is_reached = false;
                for before in self.targets[pc - 1]..pc - 1 {
                    let leaves = !self.is_data[before]
                        && self.op(before) == Op::Jmp
                        && self.targets[before] == target;
                    if leaves {
                        self.targets[before] = pc;
                        is_reached = true;
                    }
                }
                self.is_false_test[pc] = is_reached;
                if is_reached {
                    return true;
                }
                continue;
            }
            // Jumps to this one were sent on to its target. The `elseif` needs the one
            // from the condition back, a statement before `if false` its own jumps.
            for before in 0..pc {
                if self.reachable[before]
                    && !self.is_data[before]
                    && self.op(before) == Op::Jmp
                    && self.targets[before] == target
                    && self.is_plain_jump(before) != is_elseif
                {
                    self.targets[before] = pc;
                }
            }
            self.is_false_test[pc] = true;
            return true;
        }
        false
    }

    /// The unreachable statements after the instruction at `pc`, when that is a
    /// `return`, a `break` or the end of an endless loop.
    fn statements_after(&self, pc: usize) -> Option<usize> {
        let is_return = !self.is_data[pc] && self.op(pc) == Op::Return;
        if !self.reachable[pc] || !is_return && !self.is_plain_jump(pc) {
            return None;
        }
        let target = self.targets[pc];
        // Blocks between the two may end here, with a `break` of their own.
        let is_break = |from: usize| {
            // The code `break` skips includes the end of its loop.
            (from + 1..self.targets[from]).any(|skipped| {
                !self.is_data[skipped]
                    && matches!(self.op(skipped), Op::Jmp | Op::ForLoop)
                    && self.targets[skipped] <= pc
            })
        };
        let closes_block = |pc: &usize| {
            self.op(*pc) == Op::Close || self.is_plain_jump(*pc) && (is_return || is_break(*pc))
        };
        let next = (pc + 1..self.len()).find(|pc| self.reachable[*pc] || !closes_block(pc))?;
        // The compiler ends every function with a RETURN of its own.
        let is_disabled =
            next + 1 < self.len() && !self.reachable[next] && self.is_statement_code(next);
        // A block that ends in between still has to end its locals.
        let first = (pc + 1..next)
            .find(|pc| self.op(*pc) == Op::Close)
            .unwrap_or(next);
        (is_disabled && (is_return || target <= pc || is_break(pc))).then_some(first)
    }

    /// Return whether the `JMP` at `pc` closes a loop that nothing leaves.
    pub(super) fn is_endless(&self, pc: usize) -> bool {
        let header = self.target(pc);
        let leaves_inner_loop = || {
            (pc + 1..self.len()).any(|later| {
                !self.is_data[later]
                    && self.op(later) == Op::Jmp
                    && (header + 1..=pc).contains(&self.target(later))
            })
        };
        self.is_plain_jump(pc)
            && header <= pc
            && self.disabled_after[pc].is_some()
            && !leaves_inner_loop()
    }

    /// Return whether the instruction at `pc` computes something, rather than closing
    /// a block or a loop.
    fn is_statement_code(&self, pc: usize) -> bool {
        !self.is_literal(pc)
            && !matches!(
                self.op(pc),
                Op::Jmp | Op::ForLoop | Op::TForLoop | Op::Close
            )
    }

    /// Return whether `pc` is in the `LOADBOOL` pair ending a short-circuit value.
    pub(super) fn is_literal(&self, pc: usize) -> bool {
        let skips = |pc: usize| !self.is_data[pc] && self.op(pc) == Op::LoadBool && self.c(pc) != 0;
        skips(pc) || pc > 0 && skips(pc - 1)
    }

    fn mark_jumps(&mut self) {
        for pc in 0..self.len() {
            // An unreachable back jump still marks a loop: its body always leaves early.
            if self.is_data[pc] || self.op(pc) != Op::Jmp {
                continue;
            }
            // The jump after TFORLOOP closes a `for`, which its setup jump starts.
            let closes_for = pc > 0 && self.is_generic_for_test(pc - 1);
            let target = self.target(pc);
            self.is_target[target] |= self.reachable[pc];
            if target <= pc && !closes_for {
                self.back_jumps.entry(target).or_default().push(pc);
            }
        }
    }
}

fn jump_destination(pc: usize, offset: i32) -> usize {
    // `check` rejects destinations outside the function.
    usize::try_from(pc as i64 + 1 + i64::from(offset)).unwrap_or(usize::MAX)
}

fn operand(field: i32) -> usize {
    // Decoded fields other than sBx are unsigned bit ranges.
    usize::try_from(field).unwrap_or(0)
}

fn malformed(pc: usize, message: impl std::fmt::Display) -> LuaError {
    LuaError::Malformed(format!("pc {pc}: {message}"))
}
