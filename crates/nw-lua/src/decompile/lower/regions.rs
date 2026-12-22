//! Finds the short-circuit expressions whose value lands in a register.

use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
};

use crate::bytecode::SemanticOp as Op;

use super::{
    code::Code,
    flow::{Flow, writes},
};

/// Code that leaves the value of an `and`/`or`/comparison expression in `reg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ValueRegion {
    pub(super) reg: usize,
    /// The jumps that end each operand but the last, in code order: a test's pc, or
    /// the pc of a plain `JMP` when the operand is the constant `true` or `false`.
    pub(super) tests: Vec<usize>,
    /// The operand control falls into after the last test. `None` when the last test
    /// is a comparison whose own truth is the result.
    pub(super) last: Option<Range<usize>>,
    /// The `LOADBOOL reg 0 1` of the pair that turns a jump into `false` or `true`.
    pub(super) literals: Option<usize>,
    /// The first pc after the expression.
    pub(super) end: usize,
}

impl ValueRegion {
    /// Return whether the jump at `pc` leaves with the operand itself as the value.
    pub(super) fn keeps_operand(&self, code: &Code, pc: usize) -> bool {
        keeps_operand(code, pc, self.reg, self.end)
    }

    /// Return whether no `if` compiles to the region's code.
    pub(super) fn is_expression(&self, code: &Code) -> bool {
        self.literals.is_some() || self.tests.iter().any(|test| code.op(*test) == Op::TestSet)
    }

    /// Writes to the region's register that show no local holds it.
    ///
    /// Operands before the last go to a temporary, as do calls, constructors and what
    /// `..` joins, so writing one to `reg` makes `reg` a temporary.
    pub(super) fn temporary_writes<'a>(&'a self, code: &'a Code) -> impl Iterator<Item = usize> {
        let first = self.tests[0];
        let last = self.tests.last().copied().unwrap_or(first);
        // Nested `if`s that assign to one local do not jump over a test to the code after
        // it either.
        let is_expression = self.is_expression(code)
            || self
                .tests
                .iter()
                .any(|test| jump_target(code, *test) != self.end);
        let is_write = move |pc: &usize| {
            is_expression && !code.is_test(*pc) && writes(code, *pc) == (self.reg..self.reg + 1)
        };
        let is_new = move |pc: &usize| {
            match code.op(*pc) {
                Op::Call | Op::NewTable => code.a(*pc) == self.reg,
                // `..` copies its operands to temporaries, locals too.
                Op::Concat => code.b(*pc) == self.reg,
                _ => false,
            }
        };
        (first..self.end)
            .filter(move |pc| code.is_reachable(*pc) && (*pc < last && is_write(pc) || is_new(pc)))
    }

    /// Return whether the region's register shows itself to be a local.
    ///
    /// Its value is the last operand of `x = x and a or x`, or stays there while an
    /// operand is computed above it.
    pub(super) fn assigns_local(&self, code: &Code) -> bool {
        self.last.as_ref().is_some_and(Range::is_empty)
            || self
                .tests
                .iter()
                .any(|test| code.op(*test) == Op::TestSet && code.b(*test) > self.reg)
    }

    /// The region without its first operand, for when that one is a separate `if`.
    fn without_first(&self) -> Option<Self> {
        let tests = self.tests.get(1..).filter(|tests| !tests.is_empty())?;
        Some(Self {
            tests: tests.to_vec(),
            ..self.clone()
        })
    }
}

/// Value regions by their first test.
#[derive(Debug, Default)]
pub(super) struct ValueRegions(HashMap<usize, Vec<ValueRegion>>);

impl ValueRegions {
    /// Find every region. `is_declared` tells whether debug information starts a local
    /// at a pc and register.
    pub(super) fn new(
        code: &Code,
        flow: &Flow,
        is_declared: impl Fn(usize, usize) -> bool,
    ) -> Self {
        let mut regions = Self::default();
        let mut inside = vec![None; code.len()];
        // Ascending ends visit an operand's own regions before the one around it.
        for ((end, reg), literals) in candidates(code, flow, is_declared) {
            let Some(region) = find_region(code, &inside, end, reg, literals) else {
                continue;
            };
            inside[region.tests[0]..end].fill(Some(region.tests[0]));
            regions.insert(region);
        }
        regions
    }

    /// The widest region whose first test is at `pc`.
    pub(super) fn at(&self, pc: usize) -> Option<&ValueRegion> {
        self.0.get(&pc)?.last()
    }

    /// Give up on the region at `pc`, keeping what is left without its first operand.
    pub(super) fn reject(&mut self, pc: usize) {
        if let Some(region) = self.0.get_mut(&pc).and_then(Vec::pop)
            && let Some(rest) = region.without_first()
        {
            self.insert(rest);
        }
    }

    /// Give up on the region at `pc` because its last operand is not an expression.
    pub(super) fn reject_all(&mut self, pc: usize) {
        self.0.get_mut(&pc).map(Vec::pop);
    }

    fn insert(&mut self, region: ValueRegion) {
        let regions = self.0.entry(region.tests[0]).or_default();
        if !regions.contains(&region) {
            regions.push(region);
            regions.sort_by_key(|region| region.end);
        }
    }
}

fn candidates(
    code: &Code,
    flow: &Flow,
    is_declared: impl Fn(usize, usize) -> bool,
) -> BTreeMap<(usize, usize), Option<usize>> {
    let mut found = BTreeMap::new();
    let mut pc = 0;
    while pc < code.len() {
        let reg = code.a(pc);
        match code.op(pc) {
            Op::LoadBool if is_literal_pair(code, pc) => {
                found.insert((pc + 2, reg), Some(pc));
            }
            Op::TestSet => {
                found.entry((code.target(pc + 1), reg)).or_insert(None);
            }
            // `luac` turns TESTSET into TEST when the operand is already in place.
            Op::Test
                if flow.is_live(code.target(pc + 1), reg)
                    || is_declared(code.target(pc + 1), reg) =>
            {
                found.entry((code.target(pc + 1), reg)).or_insert(None);
            }
            _ => {}
        }
        pc = code.next(pc);
    }
    found
}

fn is_literal_pair(code: &Code, pc: usize) -> bool {
    let is_literal = |pc: usize, value: usize, skip: usize| {
        pc < code.len() && code.op(pc) == Op::LoadBool && code.b(pc) == value && code.c(pc) == skip
    };
    is_literal(pc, 0, 1) && is_literal(pc + 1, 1, 0) && code.a(pc) == code.a(pc + 1)
}

fn find_region(
    code: &Code,
    inside: &[Option<usize>],
    end: usize,
    reg: usize,
    literals: Option<usize>,
) -> Option<ValueRegion> {
    let last_end = match literals {
        None => Some(end),
        Some(literals) => {
            let before = literals.checked_sub(1)?;
            if code.is_plain_jump(before) {
                if code.resolve(before) != code.resolve(end) {
                    return None;
                }
                Some(before)
            } else {
                None
            }
        }
    };
    let mut is_last_in_place = false;
    if let Some(last_end) = last_end {
        let last = code.previous(last_end)?;
        // In `x = a and b or x` the last operand is already in place. Unlike in
        // `if x then end`, an operand before it is not.
        let is_set = |pc: usize| {
            code.is_test(pc)
                && code.op(pc) == Op::TestSet
                && code.a(pc) == reg
                && code.target(pc + 1) == end
        };
        is_last_in_place = last > 0
            && code.is_test(last - 1)
            && (literals.is_some() || code.a(last - 1) == reg && (0..last).rev().any(is_set));
        if !is_last_in_place && !leaves_value_in(code, last, reg) {
            return None;
        }
    }

    let mut tests = Vec::new();
    let mut starts = Vec::new();
    let mut position = last_end.or(literals)?;
    while let Some(test) = previous_test(code, inside, position) {
        let start = after_jump(code, test);
        let target = jump_target(code, test);
        let yields_operand = keeps_operand(code, test, reg, end);
        let yields_literal =
            literals.is_some_and(|literals| target == literals || target == literals + 1);
        let ends_last = tests.is_empty() && Some(start) == last_end;
        if ends_last {
            starts.push(start);
        }
        // A plain jump to the end closes the `then` block of an `if` instead.
        let skips_operand = starts.contains(&target)
            && (code.is_test(test) || Some(target) != last_end)
            // The jump to a last operand already in place is sent on to the end.
            || is_last_in_place
                && code.is_test(test)
                && code.resolve(target) == code.resolve(end);
        if !yields_operand && !yields_literal && !skips_operand {
            break;
        }
        // Nothing in `x = a and x` can write to `x` before it is read.
        let replaces_last = is_last_in_place
            && (start..position).any(|pc| !code.is_test(pc) && writes(code, pc).contains(&reg));
        if replaces_last {
            break;
        }
        if !ends_last {
            starts.push(start);
        }
        tests.push(test);
        position = test;
    }
    tests.reverse();
    let last_test = *tests.last()?;
    // An expression is only entered at its start, so tests before a place where other
    // code enters belong to that code.
    let is_entered = |first: usize| {
        (0..first).any(|pc| {
            code.is_reachable(pc)
                && code.op(pc) == Op::Jmp
                && (first + 1..end).contains(&code.target(pc))
        })
    };
    let own = tests.iter().position(|test| !is_entered(*test))?;
    tests.drain(..own);
    Some(ValueRegion {
        reg,
        tests,
        last: last_end.map(|last_end| after_jump(code, last_test)..last_end),
        literals,
        end,
    })
}

/// The pc after the jump that ends the operand at `pc`.
pub(super) fn after_jump(code: &Code, pc: usize) -> usize {
    if code.is_test(pc) { pc + 2 } else { pc + 1 }
}

/// Where the jump that ends the operand at `pc` goes.
pub(super) fn jump_target(code: &Code, pc: usize) -> usize {
    code.target(after_jump(code, pc) - 1)
}

fn keeps_operand(code: &Code, pc: usize, reg: usize, end: usize) -> bool {
    matches!(code.op(pc), Op::Test | Op::TestSet)
        && code.a(pc) == reg
        && jump_target(code, pc) == end
}

/// The jump that ends the operand before `position` in the same expression, looking
/// past nested regions.
fn previous_test(code: &Code, inside: &[Option<usize>], position: usize) -> Option<usize> {
    let mut pc = position;
    loop {
        pc = code.previous(pc)?;
        if let Some(first) = inside[pc] {
            pc = first;
            continue;
        }
        if code.is_test(pc) {
            return Some(pc);
        }
        if code.is_plain_jump(pc) {
            return Some(pc);
        }
        if ends_statement(code, pc) {
            return None;
        }
    }
}

/// Return whether the instruction at `pc` ends a statement.
pub(super) fn ends_statement(code: &Code, pc: usize) -> bool {
    match code.op(pc) {
        Op::SetGlobal
        | Op::SetUpval
        | Op::Return
        | Op::ForLoop
        | Op::ForPrep
        | Op::TForLoop
        | Op::Close => true,
        Op::Call => code.c(pc) == 1,
        Op::SetTable => !fills_constructor(code, pc),
        _ => false,
    }
}

/// Return whether the `SETTABLE` at `pc` writes to the table a `NEWTABLE` just made.
fn fills_constructor(code: &Code, pc: usize) -> bool {
    let table = code.a(pc);
    let mut at = pc;
    while let Some(previous) = code.previous(at) {
        if writes(code, previous).contains(&table) {
            return code.op(previous) == Op::NewTable;
        }
        at = previous;
    }
    false
}

/// Return whether an expression ending at `pc` can leave its value in `reg`.
fn leaves_value_in(code: &Code, pc: usize, reg: usize) -> bool {
    match code.op(pc) {
        Op::Jmp
        | Op::SetGlobal
        | Op::SetUpval
        | Op::Return
        | Op::TailCall
        | Op::ForLoop
        | Op::ForPrep
        | Op::TForLoop
        | Op::SelfOp
        | Op::Close => false,
        Op::Call | Op::VarArg if single_result(code, pc) => code.a(pc) == reg,
        Op::Call | Op::VarArg => false,
        // Table constructors end by filling the table.
        _ => code.a(pc) == reg,
    }
}

fn single_result(code: &Code, pc: usize) -> bool {
    match code.op(pc) {
        Op::Call => code.c(pc) == 2,
        _ => code.b(pc) == 2,
    }
}
