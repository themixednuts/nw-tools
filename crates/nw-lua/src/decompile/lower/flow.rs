//! Which instructions read each register value.
//!
//! `luac` reads a temporary exactly once and a local any number of times, so read
//! counts are what separate the two in a chunk stripped of debug information.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use crate::bytecode::{OpcodeTable, SemanticOp as Op};

use super::code::Code;

/// Reads of the value a register holds at one point.
#[derive(Debug, Default)]
pub(super) struct Reads {
    /// Reading pcs, repeated when one instruction reads the register twice.
    pub(super) pcs: Vec<usize>,
    /// Whether a closure captures the register, which only a local allows.
    pub(super) captured: bool,
}

/// Register reads and the definitions that reach them.
#[derive(Debug)]
pub(super) struct Flow {
    reads: RefCell<HashMap<(usize, usize), Rc<Reads>>>,
    only_reads: RefCell<HashMap<(usize, usize), Option<usize>>>,
    /// For a read of a register, the pcs that may have written it. `None` is the
    /// value on function entry.
    writers: HashMap<(usize, usize), Vec<Option<usize>>>,
    /// The register a `B == 0` or `C == 0` producer opened, per consuming pc.
    open_base: HashMap<usize, usize>,
    /// Registers whose value is still read at each pc.
    live: Vec<RegisterSet>,
}

/// A set of register indexes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RegisterSet([u64; 4]);

impl RegisterSet {
    fn insert(&mut self, reg: usize) {
        if let Some(word) = self.0.get_mut(reg / 64) {
            *word |= 1 << (reg % 64);
        }
    }

    fn remove(&mut self, reg: usize) {
        if let Some(word) = self.0.get_mut(reg / 64) {
            *word &= !(1 << (reg % 64));
        }
    }

    fn contains(&self, reg: usize) -> bool {
        self.0
            .get(reg / 64)
            .is_some_and(|word| word >> (reg % 64) & 1 != 0)
    }

    fn extend(&mut self, other: &Self) {
        for (word, other) in self.0.iter_mut().zip(other.0) {
            *word |= other;
        }
    }
}

impl Flow {
    pub(super) fn new(code: &Code, table: &OpcodeTable, registers: usize) -> Self {
        let mut flow = Self {
            reads: RefCell::default(),
            only_reads: RefCell::default(),
            writers: HashMap::new(),
            open_base: open_bases(code),
            live: vec![RegisterSet::default(); code.len()],
        };
        flow.mark_live(code, table, registers);
        for reg in 0..registers {
            flow.record_writer(code, table, None, 0, reg);
        }
        let mut pc = 0;
        while pc < code.len() {
            if code.is_reachable(pc) {
                for reg in writes(code, pc) {
                    // A TESTSET writes only on the edge that takes its jump.
                    flow.record_writer(code, table, Some(pc), code.next(pc), reg);
                }
            }
            pc = code.next(pc);
        }
        flow
    }

    /// The register the open result list consumed at `pc` starts in.
    pub(super) fn open_base(&self, pc: usize) -> Option<usize> {
        self.open_base.get(&pc).copied()
    }

    /// Return whether the value `reg` holds just before `pc` runs is read later.
    pub(super) fn is_live(&self, pc: usize, reg: usize) -> bool {
        self.live.get(pc).is_some_and(|live| live.contains(reg))
    }

    /// Reads of the value `reg` holds just before `pc` runs.
    pub(super) fn reads_from(
        &self,
        code: &Code,
        table: &OpcodeTable,
        pc: usize,
        reg: usize,
    ) -> Rc<Reads> {
        if let Some(reads) = self.reads.borrow().get(&(pc, reg)) {
            return Rc::clone(reads);
        }
        let reads = Rc::new(self.scan(code, table, pc, reg, usize::MAX));
        self.reads.borrow_mut().insert((pc, reg), Rc::clone(&reads));
        reads
    }

    /// The one instruction that reads the value `reg` holds just before `pc` runs, unless
    /// there are more or a closure captures it.
    pub(super) fn only_read(
        &self,
        code: &Code,
        table: &OpcodeTable,
        pc: usize,
        reg: usize,
    ) -> Option<usize> {
        if let Some(read) = self.only_reads.borrow().get(&(pc, reg)) {
            return *read;
        }
        // A second read settles it, which keeps this fast in a long constructor.
        let reads = self.scan(code, table, pc, reg, 2);
        let read = match reads.pcs.as_slice() {
            [read] if !reads.captured => Some(*read),
            _ => None,
        };
        self.only_reads.borrow_mut().insert((pc, reg), read);
        read
    }

    /// Return whether a read of the value written inside `defs` can also see a value
    /// written elsewhere, which makes both writes the same variable.
    pub(super) fn is_shared(
        &self,
        code: &Code,
        table: &OpcodeTable,
        defs: &std::ops::Range<usize>,
        reg: usize,
    ) -> bool {
        self.reads_from(code, table, defs.end, reg)
            .pcs
            .iter()
            .any(|read| {
                self.writers.get(&(*read, reg)).is_some_and(|writers| {
                    writers
                        .iter()
                        .any(|writer| writer.is_none_or(|pc| !defs.contains(&pc)))
                })
            })
    }

    fn record_writer(
        &mut self,
        code: &Code,
        table: &OpcodeTable,
        writer: Option<usize>,
        from: usize,
        reg: usize,
    ) {
        let reads = self.reads_from(code, table, from, reg);
        for read in &reads.pcs {
            let writers = self.writers.entry((*read, reg)).or_default();
            if !writers.contains(&writer) {
                writers.push(writer);
            }
        }
    }

    fn mark_live(&mut self, code: &Code, table: &OpcodeTable, registers: usize) {
        let mut changed = true;
        while changed {
            changed = false;
            for pc in (0..code.len()).rev() {
                if !code.is_reachable(pc) {
                    continue;
                }
                let mut live = RegisterSet::default();
                for successor in code.successors(pc).into_iter().flatten() {
                    let mut after = self.live[successor];
                    // A TESTSET writes only on the edge that takes its jump.
                    if code.op(pc) == Op::TestSet && successor == pc + 1 {
                        after.remove(code.a(pc));
                    }
                    live.extend(&after);
                }
                if code.op(pc) != Op::TestSet {
                    for reg in (0..registers).filter(|reg| ends_value(code, pc, *reg)) {
                        live.remove(reg);
                    }
                }
                if code.op(pc) == Op::Closure {
                    captured_registers(code, pc).for_each(|reg| live.insert(reg));
                }
                self.visit_reads(code, table, pc, |reg| live.insert(reg));
                if self.live[pc] != live {
                    self.live[pc] = live;
                    changed = true;
                }
            }
        }
    }

    /// Find reads of `reg` from `from` on, stopping once there are `enough`.
    fn scan(
        &self,
        code: &Code,
        table: &OpcodeTable,
        from: usize,
        reg: usize,
        enough: usize,
    ) -> Reads {
        let mut reads = Reads::default();
        let mut seen = HashSet::new();
        let mut pending = vec![from];
        while let Some(pc) = pending.pop() {
            if reads.pcs.len() >= enough {
                break;
            }
            if pc >= code.len() || !seen.insert(pc) {
                continue;
            }
            self.visit_reads(code, table, pc, |read| {
                if read == reg {
                    reads.pcs.push(pc);
                }
            });
            if code.op(pc) == Op::Closure
                && captured_registers(code, pc).any(|captured| captured == reg)
            {
                reads.captured = true;
            }
            if code.op(pc) == Op::TestSet && code.a(pc) == reg {
                pending.push(pc + 2);
                continue;
            }
            if !ends_value(code, pc, reg) {
                pending.extend(code.successors(pc).into_iter().flatten());
            }
        }
        reads
    }

    /// Return whether code in `range` declares a local and uses it.
    ///
    /// Computing a value reuses the registers of its temporaries, so only a local stays
    /// below what is computed from it.
    pub(super) fn uses_new_local(
        &self,
        code: &Code,
        table: &OpcodeTable,
        range: std::ops::Range<usize>,
    ) -> bool {
        let mut written = HashSet::new();
        let mut instructions = std::iter::successors(Some(range.start), |pc| Some(code.next(*pc)))
            .take_while(|pc| *pc < range.end);
        instructions.any(|pc| {
            let written_here = writes(code, pc);
            let mut keeps_operand = false;
            self.visit_reads(code, table, pc, |reg| {
                keeps_operand |= reg < written_here.start && written.contains(&reg);
            });
            written.extend(written_here);
            keeps_operand
        })
    }

    fn visit_reads(
        &self,
        code: &Code,
        table: &OpcodeTable,
        pc: usize,
        mut visit: impl FnMut(usize),
    ) {
        let (a, b, c) = (code.a(pc), code.b(pc), code.c(pc));
        let is_constant = |field: usize| i32::try_from(field).is_ok_and(|field| table.is_k(field));
        let mut visit_rk = |field: usize| {
            if !is_constant(field) {
                visit(field);
            }
        };
        match code.op(pc) {
            Op::Move | Op::Unm | Op::Not | Op::Len | Op::TestSet => visit(b),
            Op::GetTable | Op::SelfOp => {
                visit_rk(c);
                visit(b);
            }
            Op::SetGlobal | Op::SetUpval | Op::Test => visit(a),
            Op::SetTable => {
                visit_rk(b);
                visit_rk(c);
                visit(a);
            }
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::Eq
            | Op::Lt
            | Op::Le => {
                visit_rk(b);
                visit_rk(c);
            }
            Op::Concat => (b..=c).for_each(visit),
            Op::Call | Op::TailCall => self.list_end(pc, a, b).map_or((), |end| {
                (a..end).for_each(visit);
            }),
            Op::Return => {
                let count = b.saturating_sub(1);
                let end = if b == 0 {
                    self.open_base(pc).map_or(a, |base| base + 1)
                } else {
                    a + count
                };
                (a..end).for_each(visit);
            }
            Op::SetList => {
                let end = if b == 0 {
                    self.open_base(pc).map_or(a + 1, |base| base + 1)
                } else {
                    a + b + 1
                };
                (a..end).for_each(visit);
            }
            Op::ForPrep | Op::ForLoop | Op::TForLoop => (a..a + 3).for_each(visit),
            _ => {}
        }
    }

    fn list_end(&self, pc: usize, a: usize, b: usize) -> Option<usize> {
        if b == 0 {
            self.open_base(pc).map(|base| base + 1)
        } else {
            Some(a + b)
        }
    }
}

fn open_bases(code: &Code) -> HashMap<usize, usize> {
    let mut bases = HashMap::new();
    let mut open = None;
    let mut pc = 0;
    while pc < code.len() {
        let consumes = match code.op(pc) {
            Op::Call | Op::TailCall | Op::Return | Op::SetList => code.b(pc) == 0,
            _ => false,
        };
        if consumes && let Some(base) = open.take() {
            bases.insert(pc, base);
        }
        let produces = match code.op(pc) {
            Op::Call | Op::TailCall => code.c(pc) == 0,
            Op::VarArg => code.b(pc) == 0,
            _ => false,
        };
        if produces {
            open = Some(code.a(pc));
        }
        pc = code.next(pc);
    }
    bases
}

/// Registers whose values the `CLOSURE` at `pc` captures.
///
/// `local function f` also captures the register the closure lands in, which is not
/// the value that was there before.
fn captured_registers(code: &Code, pc: usize) -> impl Iterator<Item = usize> {
    code.captures(pc)
        .filter(|capture| code.op(*capture) == Op::Move)
        .map(|capture| code.b(capture))
        .filter(move |reg| *reg != code.a(pc))
}

/// Registers the instruction at `pc` writes.
pub(super) fn writes(code: &Code, pc: usize) -> std::ops::Range<usize> {
    let (a, b, c) = (code.a(pc), code.b(pc), code.c(pc));
    match code.op(pc) {
        Op::Move
        | Op::LoadK
        | Op::LoadBool
        | Op::GetUpval
        | Op::GetGlobal
        | Op::GetTable
        | Op::NewTable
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
        | Op::Closure
        | Op::TestSet => a..a + 1,
        Op::LoadNil => a..b + 1,
        Op::SelfOp => a..a + 2,
        Op::Call | Op::TailCall if c == 0 => a..a + 1,
        Op::Call | Op::TailCall => a..a + c - 1,
        Op::VarArg if b == 0 => a..a + 1,
        Op::VarArg => a..a + b - 1,
        Op::ForPrep => a..a + 1,
        Op::ForLoop => a..a + 4,
        Op::TForLoop => a + 2..a + 3 + c,
        _ => 0..0,
    }
}

/// Return whether the value in `reg` does not survive the instruction at `pc`.
fn ends_value(code: &Code, pc: usize, reg: usize) -> bool {
    match code.op(pc) {
        // A call leaves everything from its function register up undefined.
        Op::Call | Op::TailCall => reg >= code.a(pc),
        // FORLOOP keeps its limit and step.
        Op::ForLoop => reg == code.a(pc) || reg == code.a(pc) + 3,
        _ => writes(code, pc).contains(&reg),
    }
}
