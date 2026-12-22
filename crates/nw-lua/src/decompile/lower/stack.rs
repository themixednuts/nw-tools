//! The compiler's register stack, rebuilt while reading its output.
//!
//! `luac` keeps active locals in the lowest registers and expression temporaries
//! above them. It pushes a temporary once, reads it once, and frees it in reverse
//! order. [`Machine`] replays that: values above the locals wait in `pending` until an
//! instruction reads them, and a value that breaks the discipline must have been a
//! `local`.

use std::{cell::Cell, collections::BTreeMap, ops::Range, rc::Rc};

use crate::{
    LuaError,
    bytecode::{OpcodeTable, SemanticOp as Op},
    chunk::{Constant, Proto},
    decompile::{
        ast::{Block, Expr, FuncBody, Name, Stmt, TableField, expr_depth},
        identifier::is_valid_identifier,
    },
};

use super::{
    Closures, MAX_DEPTH,
    code::Code,
    control::Frame,
    flow::{Flow, writes},
    hints::{Hint, Hints},
    loops::Loop,
    names::{DebugLocal, Names},
    regions::ValueRegions,
    too_deep,
    values::and_nil_or,
};

/// Why lowering stopped.
#[derive(Debug)]
pub(super) enum Stop {
    /// The code tried as one expression is not one.
    NotAnExpression,
    /// The usual reading failed with this error, and `hint` names another.
    Retry {
        hint: Hint,
        error: LuaError,
    },
    Failed(LuaError),
}

impl From<LuaError> for Stop {
    fn from(error: LuaError) -> Self {
        Self::Failed(error)
    }
}

pub(super) type Step<T> = Result<T, Stop>;

pub(super) fn unsupported<T>(pc: usize, message: impl std::fmt::Display) -> Step<T> {
    Err(Stop::Failed(LuaError::Unsupported(format!(
        "pc {pc}: {message}"
    ))))
}

/// Like [`unsupported`], unless lowering again with `hint` gets further.
pub(super) fn retry<T>(hint: Hint, pc: usize, message: impl std::fmt::Display) -> Step<T> {
    unsupported(pc, message).map_err(|stop| match stop {
        Stop::Failed(error) => Stop::Retry { hint, error },
        stop => stop,
    })
}

/// A source `local` that owns a register.
#[derive(Debug)]
pub(super) struct Local {
    pub(super) name: Name,
    pub(super) captured: Cell<bool>,
    /// Block nesting the local belongs to.
    pub(super) depth: usize,
    /// Position of its declaration in that block, if a statement declares it.
    pub(super) statement: Option<usize>,
    /// First pc past its scope, when debug information gives one.
    pub(super) scope_end: Option<usize>,
}

/// The value of a register above the active locals.
#[derive(Debug, Clone)]
pub(super) enum Value {
    Expr(Expr),
    Table(TableValue),
    /// One of several results of a call or `...`. The first carries the expression.
    Results {
        index: usize,
        source: Option<Expr>,
    },
    /// A call or `...` keeping all its results, for the list that ends here.
    Open(Expr),
    /// The function register of `object:name(...)`.
    Method {
        object: Expr,
        name: Name,
    },
    /// The implicit `self` argument after a [`Value::Method`].
    Receiver,
    /// A register nothing has written.
    Unset,
}

/// A table constructor still taking fields.
#[derive(Debug, Clone)]
pub(super) struct TableValue {
    fields: Vec<(u32, TableField)>,
    /// List items stored so far.
    listed: usize,
    /// Record fields the `NEWTABLE` size hint still allows.
    records_left: usize,
    /// List items the size hint still allows.
    items_left: usize,
    /// Whether the last list item keeps all its results.
    open: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Slot {
    pub(super) value: Value,
    /// First pc that sees the value.
    pub(super) after: usize,
    /// Creation order, which list items share with record fields.
    pub(super) order: u32,
}

/// How many locals a function can have in scope (`LUAI_MAXVARS`).
const MAX_LOCALS: usize = 200;

/// How many list items one `SETLIST` stores (`LFIELDS_PER_FLUSH`).
const ITEMS_PER_BATCH: usize = 50;

/// Creation order of a slot nothing wrote, which is older than any other.
pub(super) const RESERVED: u32 = 0;

/// The register write that ends the last operand of a short-circuit expression.
#[derive(Debug)]
pub(super) struct Capture {
    pub(super) reg: usize,
    pub(super) end: usize,
    pub(super) value: Option<Expr>,
}

/// An instruction operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operand {
    Reg(usize),
    Constant(usize),
}

/// Lowering state for one function.
pub(super) struct Machine<'a> {
    pub(super) proto: &'a Proto,
    pub(super) table: &'a OpcodeTable,
    pub(super) code: Rc<Code>,
    pub(super) flow: Rc<Flow>,
    pub(super) regions: ValueRegions,
    pub(super) names: Names,
    /// Whether debug information says where locals start and end.
    pub(super) has_scopes: bool,
    pub(super) locals: Vec<Rc<Local>>,
    /// How many locals the source has in scope, which can be more than hold a register.
    pub(super) declared: usize,
    pub(super) pending: Vec<Slot>,
    pub(super) statements: Vec<Stmt>,
    pub(super) depth: usize,
    pub(super) loops: Vec<Loop>,
    /// The blocks around the current pc, outermost first.
    pub(super) frames: Vec<Frame>,
    pub(super) hints: &'a Hints,
    /// While code is tried as an expression, the newest slot it may turn into a local.
    pub(super) speculation: Option<u32>,
    pub(super) capture: Option<Capture>,
    /// Locals as they were before a speculative write dropped some.
    pub(super) dropped_locals: Option<Vec<Rc<Local>>>,
    /// Slots up to this one were computed before the expression being lowered began.
    pub(super) settled: u32,
    /// The lowest local register the current block gave back to temporaries.
    pub(super) dropped_from: usize,
    /// The condition of an `x and nil or` whose value is the next constant operand.
    pub(super) discarded: Option<Expr>,
    pub(super) closures: Closures,
    pub(super) order: u32,
    /// Creation order of the newest slot that became a local.
    pub(super) newest_declared: u32,
}

impl Machine<'_> {
    /// The first register above the locals and pending values.
    pub(super) fn top(&self) -> usize {
        self.locals.len() + self.pending.len()
    }

    pub(super) fn is_local(&self, reg: usize) -> bool {
        reg < self.locals.len()
    }

    pub(super) fn slot(&self, reg: usize) -> Option<&Slot> {
        self.pending.get(reg.checked_sub(self.locals.len())?)
    }

    pub(super) fn slot_mut(&mut self, reg: usize) -> Option<&mut Slot> {
        self.pending.get_mut(reg.checked_sub(self.locals.len())?)
    }

    /// Fail when code tried as an expression turns out to be a statement.
    pub(super) fn begin_statement(&self) -> Step<()> {
        if self.speculation.is_some() {
            Err(Stop::NotAnExpression)
        } else {
            Ok(())
        }
    }

    pub(super) fn operand(&self, field: usize) -> Operand {
        match i32::try_from(field) {
            Ok(field) if self.table.is_k(field) => {
                Operand::Constant(usize::try_from(self.table.rk_index(field)).unwrap_or(0))
            }
            _ => Operand::Reg(field),
        }
    }

    pub(super) fn constant(&self, index: usize) -> Step<Expr> {
        match self.proto.constants.get(index) {
            Some(constant) => Ok(constant_expr(constant)),
            None => Err(LuaError::Malformed(format!("constant {index} is out of range")).into()),
        }
    }

    pub(super) fn constant_name(&self, index: usize) -> Step<bstr::BString> {
        match self.proto.constants.get(index) {
            Some(Constant::Str(name)) => Ok(name.clone()),
            _ => Err(LuaError::Malformed(format!("constant {index} is not a string")).into()),
        }
    }

    /// Return whether the pending value in `reg` can be written where it is read.
    pub(super) fn is_temporary(&self, reg: usize) -> bool {
        let Some(slot) = self.slot(reg) else {
            return false;
        };
        if !matches!(slot.value, Value::Expr(_) | Value::Table(_)) || slot.order <= self.settled {
            return false;
        }
        self.flow
            .only_read(&self.code, self.table, slot.after, reg)
            .is_some()
    }

    /// Read operands in evaluation order.
    ///
    /// Temporaries on top of the stack move into the reading expression. Any other
    /// pending operand is declared as a local first. `dest` is the register the
    /// result goes to, which is the lowest one the instruction frees.
    pub(super) fn take<const N: usize>(
        &mut self,
        pc: usize,
        operands: [Operand; N],
        dest: Option<usize>,
    ) -> Step<[Expr; N]> {
        let lowest = match dest {
            Some(dest) if !self.is_local(dest) => dest,
            _ => operands
                .iter()
                .filter_map(|operand| match operand {
                    Operand::Reg(reg) if !self.is_freed(pc, *reg) => Some(*reg + 1),
                    _ => None,
                })
                .max()
                .unwrap_or(0),
        };
        let mut inlined = [None; N];
        let mut boundary = self.top();
        let mut position = N;
        while boundary > lowest.max(self.locals.len()) {
            let reg = boundary - 1;
            let Some(found) = operands[..position]
                .iter()
                .rposition(|operand| *operand == Operand::Reg(reg))
            else {
                break;
            };
            // An operand reads a local in place, so a copy of one is a local as well.
            if !self.is_temporary(reg) || self.is_local_copy(reg) {
                break;
            }
            inlined[found] = Some(reg);
            position = found;
            boundary = reg;
        }
        let last_local = operands
            .iter()
            .filter_map(|operand| match operand {
                Operand::Reg(reg) if *reg < boundary && !self.is_local(*reg) => Some(*reg),
                _ => None,
            })
            .max();
        if let Some(reg) = last_local {
            self.declare_through(pc, reg)?;
        }
        let mut taken = self
            .pending
            .split_off(boundary - self.locals.len())
            .into_iter();
        let last_constant = operands
            .iter()
            .rposition(|operand| matches!(operand, Operand::Constant(_)));
        let mut values = [const { Expr::Nil }; N];
        for (index, value) in values.iter_mut().enumerate() {
            *value = match (inlined[index], operands[index]) {
                (Some(_), _) => match taken.next() {
                    Some(slot) => finish(pc, slot.value)?,
                    None => return unsupported(pc, "operand is missing"),
                },
                (None, Operand::Constant(constant)) => {
                    let value = self.constant(constant)?;
                    match self.discarded.take_if(|_| last_constant == Some(index)) {
                        Some(cond) => and_nil_or(cond, value),
                        None => value,
                    }
                }
                (None, Operand::Reg(reg)) => self.read_local(pc, reg)?,
            };
        }
        Ok(values)
    }

    /// Return whether the instruction at `pc` frees `reg` after reading it.
    ///
    /// The next temporary goes to the lowest free register, so one placed above
    /// `reg` shows that a local still holds `reg`.
    pub(super) fn is_freed(&self, pc: usize, reg: usize) -> bool {
        if self.has_scopes {
            return true;
        }
        let mut next = self.code.next(pc);
        while next < self.code.len() {
            let written = writes(&self.code, next);
            let after = self.code.next(next);
            // A method name past 256 constants is loaded above the registers SELF
            // is about to write.
            let is_method_name = self.code.op(next) == Op::LoadK
                && after < self.code.len()
                && self.code.op(after) == Op::SelfOp
                && self.operand(self.code.c(after)) == Operand::Reg(self.code.a(next));
            if written.end > reg && !written.is_empty() && !is_method_name {
                return written.start <= reg;
            }
            next = after;
        }
        true
    }

    pub(super) fn read_local(&self, pc: usize, reg: usize) -> Step<Expr> {
        match self.locals.get(reg) {
            Some(local) => Ok(Expr::Name(local.name.clone())),
            None => unsupported(pc, format!("register {reg} is read before it is written")),
        }
    }

    /// Take the consecutive registers a call, concatenation or list reads.
    pub(super) fn take_list(&mut self, pc: usize, registers: Range<usize>) -> Step<Vec<Slot>> {
        if self.top() < registers.end {
            return unsupported(pc, "list reads registers that hold no value");
        }
        if self.top() > registers.end {
            return unsupported(pc, "list leaves values above it");
        }
        let locals = self.locals.len();
        let mut slots = (registers.start..registers.end.min(locals))
            .map(|reg| {
                Ok(Slot {
                    value: Value::Expr(self.read_local(pc, reg)?),
                    after: pc,
                    order: 0,
                })
            })
            .collect::<Step<Vec<_>>>()?;
        slots.extend(
            self.pending
                .split_off(registers.start.saturating_sub(locals)),
        );
        Ok(slots)
    }

    /// Declare every pending value up to `reg` as a local.
    pub(super) fn declare_through(&mut self, pc: usize, reg: usize) -> Step<()> {
        let Some(last) = reg.checked_sub(self.locals.len()) else {
            return Ok(());
        };
        let mut count = (last + 1).min(self.pending.len());
        while self
            .pending
            .get(count)
            .is_some_and(|slot| matches!(slot.value, Value::Results { index, .. } if index > 0))
        {
            count += 1;
        }
        if let Some(newest) = self.speculation
            && self.pending[..count].iter().any(|slot| slot.order > newest)
        {
            return Err(Stop::NotAnExpression);
        }
        if self.has_scopes && count > 0 {
            return unsupported(pc, "debug information leaves a value without a name");
        }
        let newest = self.pending[..count].iter().map(|slot| slot.order).max();
        self.newest_declared = self.newest_declared.max(newest.unwrap_or(0));
        let mut slots = self
            .pending
            .drain(..count)
            .collect::<Vec<_>>()
            .into_iter()
            .peekable();
        while let Some(slot) = slots.next() {
            let mut group = 1;
            let values = match slot.value {
                Value::Unset | Value::Expr(Expr::Nil) => {
                    while slots
                        .next_if(|slot| matches!(slot.value, Value::Unset | Value::Expr(Expr::Nil)))
                        .is_some()
                    {
                        group += 1;
                    }
                    Vec::new()
                }
                Value::Results {
                    index: 0,
                    source: Some(source),
                } => {
                    while slots
                        .next_if(
                            |slot| matches!(slot.value, Value::Results { index, .. } if index > 0),
                        )
                        .is_some()
                    {
                        group += 1;
                    }
                    vec![source]
                }
                value => vec![finish(pc, value)?],
            };
            self.count_locals(pc, group)?;
            let first = self.locals.len();
            let names = (first..first + group)
                .map(|reg| self.names.local(reg))
                .collect();
            self.declare(names, None, values);
        }
        Ok(())
    }

    /// Declare everything pending, as happens where a statement starts.
    pub(super) fn declare_all(&mut self, pc: usize) -> Step<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.declare_through(pc, self.top() - 1)
    }

    /// Count `count` more locals in scope.
    pub(super) fn count_locals(&mut self, pc: usize, count: usize) -> Step<()> {
        self.declared += count;
        if self.declared <= MAX_LOCALS {
            return Ok(());
        }
        retry(
            Hint::CloseScopes,
            pc,
            format!("more than {MAX_LOCALS} locals are in scope"),
        )
    }

    /// Emit `local names = values` and give the names the next registers.
    pub(super) fn declare(
        &mut self,
        names: Vec<Name>,
        scope_end: Option<usize>,
        mut values: Vec<Expr>,
    ) {
        let statement = Some(self.statements.len());
        // `local x = function` lets the body see an outer `x`; `local function x`
        // does not.
        let is_shadowing = match (names.as_slice(), values.as_slice()) {
            ([name], [Expr::Function(body)]) => self.captures_outer(body, name),
            _ => false,
        };
        self.locals.extend(names.iter().map(|name| {
            Rc::new(Local {
                name: name.clone(),
                captured: Cell::new(false),
                depth: self.depth,
                statement,
                scope_end,
            })
        }));
        if let ([name], [Expr::Function(_)]) = (names.as_slice(), values.as_slice())
            && !self.names.is_global(name)
            && !is_shadowing
            && let Some(Expr::Function(body)) = values.pop()
        {
            self.statements.push(Stmt::Function {
                name: name.clone(),
                body,
                local: true,
            });
            return;
        }
        self.statements.push(Stmt::Local {
            names,
            attribs: Vec::new(),
            values,
        });
    }

    /// Return whether `body` captures a variable other than `name` with its spelling.
    fn captures_outer(&self, body: &FuncBody, name: &Name) -> bool {
        body.closure
            .and_then(|pc| self.closures.get(&pc))
            .is_some_and(|(_, captured)| {
                captured
                    .iter()
                    .any(|outer| outer.as_bytes() == name.as_bytes() && !outer.same_binding(name))
            })
    }

    /// Write `value` to `reg`. `writers` spans the instructions that computed it.
    ///
    /// Returns the pc to continue from.
    pub(super) fn define(
        &mut self,
        reg: usize,
        value: Value,
        writers: Range<usize>,
    ) -> Step<usize> {
        let next = writers.end;
        if self.is_captured_write(reg, next)
            && let Some(capture) = &mut self.capture
        {
            capture.value = Some(finish(writers.start, value)?);
            return Ok(next);
        }
        if !self.is_local(reg) && reg < self.top() {
            // Something still pending is overwritten, so it was a variable.
            self.declare_through(writers.start, reg)?;
        }
        if self.is_local(reg) {
            if !self.is_reused(reg, &writers) {
                self.begin_statement()?;
                let target = self.read_local(writers.start, reg)?;
                let value = finish(writers.start, value)?;
                return self.assign(writers.start, target, value, next);
            }
            self.reuse(writers.start, reg)?;
        }
        self.reserve(reg, writers.start)?;
        self.push(value, next);
        self.check_depth()?;
        Ok(next)
    }

    /// Make `reg` free for a new value, because the scope of the local in it ended.
    pub(super) fn reuse(&mut self, pc: usize, reg: usize) -> Step<()> {
        self.declare_all(pc)?;
        if self.speculation.is_some() && self.dropped_locals.is_none() {
            self.dropped_locals = Some(self.locals.clone());
        }
        if self.hints.closes_scopes() && self.speculation.is_none() {
            self.end_scope(pc, reg)?;
        } else {
            self.locals.truncate(reg);
        }
        self.dropped_from = self.dropped_from.min(reg);
        Ok(())
    }

    /// Return whether a write to `reg` that ends at `next` is the captured one.
    pub(super) fn is_captured_write(&self, reg: usize, next: usize) -> bool {
        self.capture.as_ref().is_some_and(|capture| {
            capture.reg == reg && capture.end == next && capture.value.is_none()
        })
    }

    /// Fill the registers below `reg` that nothing wrote.
    ///
    /// They belong to `local x` statements, which compile to nothing when no code
    /// reads the `nil`. Those come before whatever is being lowered.
    pub(super) fn reserve(&mut self, reg: usize, pc: usize) -> Step<()> {
        while self.top() < reg {
            self.expect_unwritten(pc, self.top())?;
            self.pending.push(Slot {
                value: Value::Unset,
                after: pc,
                order: RESERVED,
            });
        }
        Ok(())
    }

    /// Fail if code from `pc` reads what a value whose scope has ended left in `reg`.
    ///
    /// `luac` sets a `local x` to `nil` unless nothing can have written its register.
    pub(super) fn expect_unwritten(&self, pc: usize, reg: usize) -> Step<()> {
        let is_written =
            |before| self.code.is_reachable(before) && writes(&self.code, before).contains(&reg);
        let mut before =
            std::iter::successors(self.code.previous(pc), |pc| self.code.previous(*pc));
        if self.flow.is_live(pc, reg) && before.any(is_written) {
            return unsupported(pc, format!("register {reg} is read after its scope"));
        }
        Ok(())
    }

    /// Fail when an expression gets too deep to work with.
    fn check_depth(&mut self) -> Step<()> {
        // Measuring takes as long as the expressions are large.
        if self.order.is_multiple_of(1024)
            && self.pending.iter_mut().any(|slot| match &mut slot.value {
                Value::Expr(value) => expr_depth(value) > MAX_DEPTH,
                _ => false,
            })
        {
            return Err(too_deep().into());
        }
        Ok(())
    }

    pub(super) fn push(&mut self, value: Value, after: usize) {
        self.order += 1;
        self.pending.push(Slot {
            value,
            after,
            order: self.order,
        });
    }

    /// Return whether a write to a local's register starts a temporary instead.
    ///
    /// That is certain when the value ends up in an argument list, which never reads
    /// a local in place.
    pub(super) fn is_reused(&self, reg: usize, writers: &Range<usize>) -> bool {
        if self.has_scopes || reg < usize::from(self.proto.num_params) {
            return false;
        }
        if self.is_closed_by_block(reg) {
            return true;
        }
        if self.locals[reg].captured.get() {
            return false;
        }
        // Assigning a call or a table constructor to a local ends with a MOVE.
        if self.code.previous(writers.end).is_some_and(|pc| {
            matches!(self.code.op(pc), Op::Call | Op::NewTable | Op::SelfOp)
                && self.code.a(pc) == reg
                || self.hints.is_fresh(pc)
        }) {
            return true;
        }
        let mut writers = writers.clone();
        for _ in 0..self.code.len() {
            let read = self
                .flow
                .only_read(&self.code, self.table, writers.end, reg);
            let Some(read) = read else {
                return false;
            };
            if self.flow.is_shared(&self.code, self.table, &writers, reg) {
                return false;
            }
            match self.code.op(read) {
                Op::Call | Op::TailCall | Op::Concat | Op::SelfOp | Op::ForPrep | Op::TForLoop => {
                    return self.code.op(read) != Op::SelfOp || self.code.a(read) == reg;
                }
                Op::SetList => return true,
                Op::Return => return self.code.b(read) != 2,
                // `a.b.c` rewrites its own temporary at each step.
                Op::GetTable
                | Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Pow
                | Op::Unm
                | Op::Not
                | Op::Len
                    if self.code.a(read) == reg =>
                {
                    writers = read..self.code.next(read);
                }
                _ => return false,
            }
        }
        false
    }

    /// End the scope of the locals from `reg` up, in the middle of a block.
    pub(super) fn end_scope(&mut self, pc: usize, reg: usize) -> Step<()> {
        self.declare_all(pc)?;
        let Some(local) = self.locals.get(reg) else {
            return Ok(());
        };
        let statement = local.statement.filter(|_| local.depth == self.depth);
        let shares_statement = reg > 0 && {
            let below = &self.locals[reg - 1];
            (below.depth, below.statement) == (local.depth, local.statement)
        };
        self.locals.truncate(reg);
        if let Some(statement) = statement
            && !shares_statement
        {
            let body = self.statements.split_off(statement);
            self.declared -= declared_names(&body);
            self.statements.push(Stmt::Do(Block::new(body)));
        }
        Ok(())
    }

    /// Start and end the locals debug information puts at `pc`.
    pub(super) fn sync_scopes(&mut self, pc: usize) -> Step<()> {
        if !self.has_scopes || self.speculation.is_some() {
            return Ok(());
        }
        self.end_scopes(pc)?;
        // A local declared last in its block has a scope without code.
        self.start_scopes(pc, |local| local.end == pc)?;
        self.end_scopes(pc)?;
        self.start_scopes(pc, |_| true)
    }

    fn end_scopes(&mut self, pc: usize) -> Step<()> {
        let ended = self
            .locals
            .iter()
            .position(|local| local.scope_end.is_some_and(|end| end <= pc));
        match ended {
            // CLOSE ends the scope itself.
            Some(ended) if self.code.op(pc) != Op::Close => self.end_scope(pc, ended),
            _ => Ok(()),
        }
    }

    /// Fail when code tried as an expression declares a local at `pc`.
    pub(super) fn expect_no_local(&self, pc: usize) -> Step<()> {
        if self.speculation.is_some()
            && self.has_scopes
            && self.starting_locals(pc).next().is_some()
        {
            return Err(Stop::NotAnExpression);
        }
        Ok(())
    }

    /// The locals debug information starts at `pc` that are not declared yet.
    fn starting_locals(&self, pc: usize) -> impl Iterator<Item = &DebugLocal> {
        self.names.debug_locals().filter(move |local| {
            local.start == pc
                && local.reg >= self.locals.len()
                && !DebugLocal::is_internal(self.proto, local.index)
        })
    }

    /// Declare the debug locals that start at `pc` and satisfy `wanted`.
    pub(super) fn start_scopes(
        &mut self,
        pc: usize,
        wanted: impl Fn(&DebugLocal) -> bool,
    ) -> Step<()> {
        if !self.has_scopes {
            return Ok(());
        }
        let starting = self
            .starting_locals(pc)
            .filter(|local| wanted(local))
            .cloned()
            .collect::<Vec<_>>();
        let (Some(first), Some(last)) = (starting.first(), starting.last()) else {
            return Ok(());
        };
        if first.reg != self.locals.len() || last.reg + 1 - first.reg != starting.len() {
            return unsupported(pc, "debug information does not match the registers");
        }
        let scope_end = last.end;
        let mut slots = std::mem::take(&mut self.pending);
        // `local a = x, y` evaluates `y` for nothing.
        let missing = starting.len().saturating_sub(slots.len());
        while slots
            .last()
            .is_some_and(|slot| matches!(slot.value, Value::Unset | Value::Expr(Expr::Nil)))
        {
            slots.pop();
        }
        let count = slots.len();
        let mut values = expressions(pc, slots, Truncated::Bare)?;
        if (count < starting.len() || missing > 0)
            && matches!(values.last(), Some(Expr::Call { .. } | Expr::VarArg))
            && values.len() == count
        {
            // A lone call would fill the names after it as well.
            values.push(Expr::Nil);
        }
        let names = starting
            .iter()
            .map(|local| self.names.debug_local(local))
            .collect();
        self.count_locals(pc, starting.len())?;
        self.declare(names, Some(scope_end), values);
        Ok(())
    }
}

/// How many locals `statements` leave in scope.
fn declared_names(statements: &[Stmt]) -> usize {
    statements
        .iter()
        .map(|statement| match statement {
            Stmt::Local { names, .. } => names.len(),
            Stmt::Function { local: true, .. } => 1,
            _ => 0,
        })
        .sum()
}

/// What to do with a call or `...` that ends a list but keeps only one result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Truncated {
    /// The list has a fixed length, so nothing is needed.
    Bare,
    /// Parenthesize it.
    Parenthesized,
}

/// Turn list registers into source expressions.
pub(super) fn expressions(pc: usize, slots: Vec<Slot>, truncated: Truncated) -> Step<Vec<Expr>> {
    let mut expressions = Vec::with_capacity(slots.len());
    let mut slots = slots.into_iter().peekable();
    while let Some(slot) = slots.next() {
        let is_last = slots.peek().is_none();
        match slot.value {
            Value::Results {
                index: 0,
                source: Some(source),
            } => {
                while slots
                    .next_if(|slot| matches!(slot.value, Value::Results { index, .. } if index > 0))
                    .is_some()
                {}
                if slots.peek().is_some() {
                    return unsupported(pc, "several results in the middle of a list");
                }
                expressions.push(source);
            }
            Value::Open(value) if is_last => expressions.push(value),
            value => {
                let value = finish(pc, value)?;
                expressions.push(if is_last && truncated == Truncated::Parenthesized {
                    one_result(value)
                } else {
                    value
                });
            }
        }
    }
    Ok(expressions)
}

/// Keep a call or `...` from expanding at the end of a list.
fn one_result(value: Expr) -> Expr {
    if matches!(value, Expr::Call { .. } | Expr::VarArg) {
        Expr::Paren(Box::new(value))
    } else {
        value
    }
}

/// Turn a register's value into the expression that computes it.
pub(super) fn finish(pc: usize, value: Value) -> Step<Expr> {
    match value {
        Value::Expr(value) => Ok(value),
        Value::Table(table) => Ok(table.finish()),
        Value::Results { .. } => unsupported(pc, "one of several results is used alone"),
        Value::Open(_) => unsupported(pc, "an open result list is used as a value"),
        Value::Method { .. } | Value::Receiver => {
            unsupported(pc, "a method is looked up but not called")
        }
        Value::Unset => Ok(Expr::Nil),
    }
}

impl TableValue {
    pub(super) const fn new(items: usize, records: usize) -> Self {
        Self {
            fields: Vec::new(),
            listed: 0,
            records_left: records,
            items_left: items,
            open: false,
        }
    }

    /// Return whether the constructor can still take a `key = value` field, with
    /// `items` values waiting above it.
    pub(super) const fn takes_record(&self, items: usize) -> bool {
        self.records_left > 0 && items <= self.items_left
    }

    pub(super) fn push_record(&mut self, order: u32, key: Expr, value: Expr) {
        self.records_left = self.records_left.saturating_sub(1);
        let field = match key {
            Expr::Str(name) if is_valid_identifier(&name) => TableField::Named {
                name: Name::new(name),
                value,
            },
            key => TableField::ExprKey { key, value },
        };
        self.fields.push((order, field));
    }

    /// Add the list items `SETLIST` stores as the `batch`th fifty.
    pub(super) fn push_items(&mut self, pc: usize, batch: usize, slots: Vec<Slot>) -> Step<()> {
        if self.open || batch.checked_sub(1) != Some(self.listed / ITEMS_PER_BATCH) {
            return unsupported(pc, "list items are stored out of order");
        }
        self.listed += slots.len();
        self.open = matches!(
            slots.last(),
            Some(Slot {
                value: Value::Open(_),
                ..
            })
        );
        self.items_left = self.items_left.saturating_sub(slots.len());
        for slot in slots {
            let value = match slot.value {
                Value::Open(value) => value,
                value => finish(pc, value)?,
            };
            self.fields.push((slot.order, TableField::List(value)));
        }
        Ok(())
    }

    fn finish(mut self) -> Expr {
        // List items are stored after the record fields written between them.
        self.fields.sort_by_key(|(order, _)| *order);
        let mut fields = self
            .fields
            .into_iter()
            .map(|(_, field)| field)
            .collect::<Vec<_>>();
        if !self.open
            && let Some(TableField::List(value)) = fields.last_mut()
        {
            *value = one_result(std::mem::replace(value, Expr::Nil));
        }
        Expr::Table(fields)
    }
}

fn constant_expr(constant: &Constant) -> Expr {
    match constant {
        Constant::Nil => Expr::Nil,
        Constant::Boolean(true) => Expr::True,
        Constant::Boolean(false) => Expr::False,
        Constant::Number(value) => Expr::Number(*value),
        Constant::Integer(value) => Expr::Integer(*value),
        Constant::Str(value) => Expr::Str(value.clone()),
    }
}

/// Registers read, by position in the source, for one store of a multiple assignment.
#[derive(Debug, Default)]
pub(super) struct StoreReads {
    pub(super) target: Vec<usize>,
    pub(super) value: Option<usize>,
}

/// Slots taken out of the stack by register.
pub(super) type Taken = BTreeMap<usize, Slot>;
