//! Lowers the instructions that compute and store values.

use std::rc::Rc;

use crate::{
    bytecode::SemanticOp as Op,
    decompile::{
        ast::{BinOp, Block, Expr, FuncBody, Name, Stmt, UnOp},
        identifier::is_valid_identifier,
    },
    ir::TableSizeHint,
};

use super::stack::{
    Local, Machine, Operand, Slot, Step, StoreReads, TableValue, Taken, Truncated, Value,
    expressions, finish, unsupported,
};

impl Machine<'_> {
    /// Lower the instruction at `pc`, which is no jump or test, and return the next pc.
    pub(super) fn instruction(&mut self, pc: usize) -> Step<usize> {
        let code = Rc::clone(&self.code);
        let (a, b, c) = (code.a(pc), code.b(pc), code.c(pc));
        let writers = pc..code.next(pc);
        if let Some(op) = arithmetic(code.op(pc)) {
            let (lhs, rhs) = self.arithmetic_operands(pc, a, b, c)?;
            return self.define(a, Value::Expr(binary(op, lhs, rhs)), writers);
        }
        match code.op(pc) {
            Op::Move => {
                // A temporary only moves down into a local.
                let is_store = self.is_local(a) || a < self.top() && a < b;
                if is_store && !self.is_captured_write(a, writers.end) {
                    // Copying a temporary down is how `x = f()` ends.
                    self.begin_store()?;
                    if let Some(next) = self.multiple_assignment(pc, None)? {
                        return Ok(next);
                    }
                }
                let [value] = self.take(pc, [Operand::Reg(b)], Some(a))?;
                self.define(a, Value::Expr(value), writers)
            }
            Op::LoadK => {
                let value = self.constant(code.bx(pc))?;
                self.define(a, Value::Expr(value), writers)
            }
            Op::LoadBool => {
                let value = if b == 0 { Expr::False } else { Expr::True };
                self.define(a, Value::Expr(value), writers)
            }
            Op::LoadNil => {
                for reg in a..=b {
                    self.define(reg, Value::Expr(Expr::Nil), writers.clone())?;
                }
                Ok(writers.end)
            }
            Op::GetUpval => {
                let value = self.upvalue(pc, b)?;
                self.define(a, Value::Expr(value), writers)
            }
            Op::GetGlobal => {
                let name = self.constant_name(code.bx(pc))?;
                self.define(a, Value::Expr(Expr::Global(name)), writers)
            }
            Op::GetTable => {
                if let Some(next) = self.index_under_number(pc)? {
                    return Ok(next);
                }
                let [object, key] = self.take(pc, [Operand::Reg(b), self.operand(c)], Some(a))?;
                self.define(a, Value::Expr(index(object, key)), writers)
            }
            Op::SetGlobal | Op::SetUpval | Op::SetTable => self.store(pc),
            Op::NewTable => {
                let capacity = |hint| {
                    u16::try_from(hint).map_or(0, |hint| {
                        TableSizeHint::from_encoded(hint).decoded_capacity()
                    })
                };
                let table = TableValue::new(capacity(b), capacity(c));
                self.define(a, Value::Table(table), writers)
            }
            Op::SelfOp => self.method(pc),
            Op::Unm | Op::Not | Op::Len => {
                let op = match code.op(pc) {
                    Op::Unm => UnOp::Neg,
                    Op::Not => UnOp::Not,
                    _ => UnOp::Len,
                };
                let [operand] = self.take(pc, [Operand::Reg(b)], Some(a))?;
                let value = Expr::Unary {
                    op,
                    operand: Box::new(operand),
                };
                self.define(a, Value::Expr(value), writers)
            }
            Op::Concat => {
                let slots = self.take_list(pc, b..c + 1)?;
                let value = expressions(pc, slots, Truncated::Bare)?
                    .into_iter()
                    .rev()
                    .reduce(|rest, value| binary(BinOp::Concat, value, rest));
                let Some(value) = value else {
                    return unsupported(pc, "concatenation has no operands");
                };
                self.define(a, Value::Expr(value), writers)
            }
            Op::Call | Op::TailCall => self.call(pc),
            Op::Return => self.return_statement(pc),
            Op::SetList => self.list_items(pc),
            Op::Closure => self.closure(pc),
            Op::VarArg => self.results(pc, a, b, Expr::VarArg),
            other => unsupported(pc, format!("{other:?} is out of place")),
        }
    }

    fn upvalue(&self, pc: usize, index: usize) -> Step<Expr> {
        match self.names.upvalue(index) {
            Some(name) => Ok(Expr::Name(name.clone())),
            None => unsupported(pc, format!("upvalue {index} is out of range")),
        }
    }

    fn arithmetic_operands(
        &mut self,
        pc: usize,
        dest: usize,
        lhs: usize,
        rhs: usize,
    ) -> Step<(Expr, Expr)> {
        let (lhs, rhs) = (self.operand(lhs), self.operand(rhs));
        // A number on the left is only loaded once the right side is known not to fold.
        if let (Operand::Reg(left), Operand::Reg(right)) = (lhs, rhs)
            && left > right
            && !self.is_local(right)
            && self.slot(left).is_some_and(|slot| {
                matches!(slot.value, Value::Expr(Expr::Number(_) | Expr::Integer(_)))
            })
        {
            let [rhs, lhs] = self.take(pc, [rhs, lhs], Some(dest))?;
            return Ok((lhs, rhs));
        }
        let [lhs, rhs] = self.take(pc, [lhs, rhs], Some(dest))?;
        Ok((lhs, rhs))
    }

    /// Lower `number * object[key]` when both constants are past what an operand can
    /// name.
    ///
    /// `luac` then loads the number between the key and the `GETTABLE` reading it.
    fn index_under_number(&mut self, pc: usize) -> Step<Option<usize>> {
        let code = Rc::clone(&self.code);
        let (object, key, next) = (code.b(pc), code.a(pc), code.next(pc));
        let Some(op) = arithmetic(code.op(next)) else {
            return Ok(None);
        };
        let is_under_number = code.c(pc) == key
            && key == object + 1
            && self.top() == key + 2
            && !self.is_local(object)
            && !code.is_target(next)
            && (code.b(next), code.c(next)) == (key + 1, key)
            && matches!(
                self.pending.last(),
                Some(Slot {
                    value: Value::Expr(Expr::Number(_) | Expr::Integer(_)),
                    ..
                })
            );
        if !is_under_number {
            return Ok(None);
        }
        let Some(number) = self.pending.pop() else {
            return Ok(None);
        };
        let number = finish(pc, number.value)?;
        let operands = [Operand::Reg(object), Operand::Reg(key)];
        let [object, key] = self.take(pc, operands, Some(object))?;
        let value = binary(op, number, index(object, key));
        self.define(code.a(next), Value::Expr(value), pc..code.next(next))
            .map(Some)
    }

    fn method(&mut self, pc: usize) -> Step<usize> {
        let (a, b, c) = (self.code.a(pc), self.code.b(pc), self.code.c(pc));
        let key = match self.operand(c) {
            Operand::Constant(index) => self.constant(index)?,
            // Past 256 constants the name is loaded above the two result registers.
            Operand::Reg(reg) if reg + 1 == self.top() && !self.is_local(reg) => {
                let Some(slot) = self.pending.pop() else {
                    return unsupported(pc, "method name is missing");
                };
                while matches!(
                    self.pending.last(),
                    Some(Slot {
                        value: Value::Unset,
                        ..
                    })
                ) && self.top() > a.max(b + 1)
                {
                    self.pending.pop();
                }
                finish(pc, slot.value)?
            }
            Operand::Reg(_) => return unsupported(pc, "method name is not a constant"),
        };
        let Expr::Str(name) = key else {
            return unsupported(pc, "method name is not a string");
        };
        let [object] = self.take(pc, [Operand::Reg(b)], Some(a))?;
        if !is_valid_identifier(&name) && !matches!(object, Expr::Name(_)) {
            // `object["end"](object)` evaluates the object twice.
            return unsupported(pc, "method name is not an identifier");
        }
        let next = self.code.next(pc);
        let value = Value::Method {
            object,
            name: Name::new(name),
        };
        self.define(a, value, pc..next)?;
        self.push(Value::Receiver, next);
        Ok(next)
    }

    fn call(&mut self, pc: usize) -> Step<usize> {
        let (a, b, c) = (self.code.a(pc), self.code.b(pc), self.code.c(pc));
        let end = self.list_end(pc, a, b)?;
        let mut slots = self.take_list(pc, a..end)?.into_iter();
        let (func, method) = match slots.next().map(|slot| slot.value) {
            Some(Value::Method { object, name }) => {
                if !matches!(slots.next().map(|slot| slot.value), Some(Value::Receiver)) {
                    return unsupported(pc, "method call lost its receiver");
                }
                (object, Some(name))
            }
            Some(func) => (finish(pc, func)?, None),
            None => return unsupported(pc, "call has no function"),
        };
        let args = expressions(pc, slots.collect(), Truncated::Parenthesized)?;
        let call = Expr::Call {
            func: Box::new(func),
            args,
            method,
        };
        if c == 1 {
            self.begin_statement()?;
            self.declare_all(pc)?;
            self.statements.push(Stmt::Call(call));
            return Ok(self.code.next(pc));
        }
        self.results(pc, a, c, call)
    }

    /// Put the results of `source` in `dest` and up. `count` is one more than the
    /// number of results, or zero to keep all of them.
    fn results(&mut self, pc: usize, dest: usize, count: usize, source: Expr) -> Step<usize> {
        let writers = pc..self.code.next(pc);
        match count {
            0 => self.define(dest, Value::Open(source), writers),
            1 => {
                self.begin_statement()?;
                Ok(writers.end)
            }
            2 => self.define(dest, Value::Expr(source), writers),
            _ => {
                let first = Value::Results {
                    index: 0,
                    source: Some(source),
                };
                self.define(dest, first, writers.clone())?;
                for index in 1..count - 1 {
                    self.push(
                        Value::Results {
                            index,
                            source: None,
                        },
                        writers.end,
                    );
                }
                Ok(writers.end)
            }
        }
    }

    /// One past the last register of a list starting at `first`. `count` includes
    /// `first`, or is zero when an open result list ends it.
    fn list_end(&self, pc: usize, first: usize, count: usize) -> Step<usize> {
        if count > 0 {
            return Ok(first + count);
        }
        match self.flow.open_base(pc) {
            Some(base) if base >= first => Ok(base + 1),
            _ => unsupported(pc, "list has no open result to end it"),
        }
    }

    fn return_statement(&mut self, pc: usize) -> Step<usize> {
        self.begin_statement()?;
        let (a, b) = (self.code.a(pc), self.code.b(pc));
        let values = match b {
            1 => Vec::new(),
            2 => self.take(pc, [Operand::Reg(a)], None)?.to_vec(),
            _ => {
                let end = if b == 0 {
                    self.list_end(pc, a, 0)?
                } else {
                    a + b - 1
                };
                let slots = self.take_list(pc, a..end)?;
                expressions(pc, slots, Truncated::Parenthesized)?
            }
        };
        let values = match <[Expr; 1]>::try_from(values) {
            // `return (f())` returns one value.
            Ok([value]) if b == 2 && matches!(value, Expr::Call { .. } | Expr::VarArg) => {
                vec![Expr::Paren(Box::new(value))]
            }
            Ok([value]) => vec![value],
            Err(values) => values,
        };
        self.declare_all(pc)?;
        self.statements.push(Stmt::Return(values));
        Ok(self.code.next(pc))
    }

    fn list_items(&mut self, pc: usize) -> Step<usize> {
        let (a, b) = (self.code.a(pc), self.code.b(pc));
        let end = if b == 0 {
            self.list_end(pc, a, 0)?
        } else {
            a + b + 1
        };
        if self.is_local(a) {
            return unsupported(pc, "list items go to a table that is already a local");
        }
        let batch = match self.code.c(pc) {
            // A batch number too large for the instruction follows it.
            0 => usize::try_from(self.proto.code[pc + 1]).unwrap_or(usize::MAX),
            batch => batch,
        };
        let items = self.take_list(pc, a + 1..end)?;
        let next = self.code.next(pc);
        match self.slot_mut(a) {
            Some(Slot {
                value: Value::Table(table),
                after,
                ..
            }) => {
                table.push_items(pc, batch, items)?;
                *after = next;
                Ok(next)
            }
            _ => unsupported(pc, "list items go to something that is no constructor"),
        }
    }

    fn closure(&mut self, pc: usize) -> Step<usize> {
        let code = Rc::clone(&self.code);
        let dest = code.a(pc);
        let writers = pc..code.next(pc);
        let captured_register = |capture| (code.op(capture) == Op::Move).then(|| code.b(capture));
        for reg in code.captures(pc).filter_map(captured_register) {
            if reg != dest && !self.is_local(reg) {
                self.declare_through(pc, reg)?;
            }
        }

        // A closure that captures its own register is `local function f`.
        let captures_itself = code
            .captures(pc)
            .filter_map(captured_register)
            .any(|reg| reg == dest);
        if captures_itself && !self.is_local(dest) && dest < self.top() {
            // `local f = x` before `f = function() f() end`.
            self.declare_through(pc, dest)?;
        }
        if captures_itself {
            self.begin_statement()?;
            if self.is_local(dest) && self.is_closed_by_block(dest) {
                self.reuse(pc, dest)?;
            }
        }
        if !self.is_local(dest) && captures_itself {
            self.reserve(dest, pc)?;
            self.declare_all(pc)?;
            let debug = self
                .names
                .debug_locals()
                .find(|local| {
                    // The scope starts once the function is stored.
                    self.has_scopes && local.start == writers.end && local.reg == dest
                })
                .cloned();
            let name = match &debug {
                Some(debug) => self.names.debug_local(debug),
                None => self.names.local(dest),
            };
            self.count_locals(pc, 1)?;
            self.locals.push(Rc::new(Local {
                name: name.clone(),
                captured: false.into(),
                depth: self.depth,
                statement: Some(self.statements.len()),
                scope_end: debug.map(|debug| debug.end),
            }));
            let body = self.function_body(pc)?;
            self.statements.push(Stmt::Function {
                name,
                body,
                local: true,
            });
            return Ok(writers.end);
        }
        let body = self.function_body(pc)?;
        self.define(dest, Value::Expr(Expr::Function(body)), writers)
    }

    /// Note what the `CLOSURE` at `pc` captures. Its body is lowered later.
    fn function_body(&mut self, pc: usize) -> Step<FuncBody> {
        let mut captured = Vec::new();
        for capture in self.code.captures(pc) {
            let source = self.code.b(capture);
            captured.push(match self.code.op(capture) {
                Op::Move => {
                    let Some(local) = self.locals.get(source) else {
                        return unsupported(pc, "closure captures a register that is no local");
                    };
                    local.captured.set(true);
                    local.name.clone()
                }
                Op::GetUpval => match self.names.upvalue(source) {
                    Some(name) => name.clone(),
                    None => return unsupported(pc, "closure captures a missing upvalue"),
                },
                _ => return unsupported(pc, "closure captures are malformed"),
            });
        }
        self.closures.insert(pc, (self.code.bx(pc), captured));
        Ok(FuncBody::missing(pc))
    }

    fn store(&mut self, pc: usize) -> Step<usize> {
        let (a, b, c) = (self.code.a(pc), self.code.b(pc), self.code.c(pc));
        let next = self.code.next(pc);
        if self.code.op(pc) == Op::SetTable && self.is_open_constructor(pc) {
            let [key, value] = self.take(pc, [self.operand(b), self.operand(c)], Some(a + 1))?;
            self.order += 1;
            let order = self.order;
            if let Some(Slot {
                value: Value::Table(table),
                after,
                ..
            }) = self.slot_mut(a)
            {
                table.push_record(order, key, value);
                *after = next;
                return Ok(next);
            }
            return unsupported(pc, "a table constructor lost its table");
        }
        self.begin_store()?;
        if let Some(next) = self.multiple_assignment(pc, None)? {
            return Ok(next);
        }
        let (target, value) = match self.code.op(pc) {
            Op::SetGlobal => {
                let [value] = self.take(pc, [Operand::Reg(a)], None)?;
                let name = self.constant_name(self.code.bx(pc))?;
                (Expr::Global(name), value)
            }
            Op::SetUpval => {
                let [value] = self.take(pc, [Operand::Reg(a)], None)?;
                (self.upvalue(pc, b)?, value)
            }
            _ => {
                let operands = [Operand::Reg(a), self.operand(b), self.operand(c)];
                let [object, key, value] = self.take(pc, operands, None)?;
                (index(object, key), value)
            }
        };
        self.declare_all(pc)?;
        self.push_assignment(vec![target], vec![value]);
        Ok(next)
    }

    fn begin_store(&self) -> Step<()> {
        self.begin_statement()
    }

    /// Return whether the `SETTABLE` at `pc` is a field of a constructor.
    fn is_open_constructor(&self, pc: usize) -> bool {
        let table = self.code.a(pc);
        let operands = [self.operand(self.code.b(pc)), self.operand(self.code.c(pc))];
        if self.is_local(table) || operands.contains(&Operand::Reg(table)) {
            return false;
        }
        let consumed = operands
            .iter()
            .filter(|operand| matches!(operand, Operand::Reg(reg) if *reg > table))
            .count();
        let items = (self.top().saturating_sub(table + 1)).saturating_sub(consumed);
        self.slot(table).is_some_and(|slot| {
            self.speculation.is_none_or(|newest| slot.order > newest)
                && matches!(&slot.value, Value::Table(table) if table.takes_record(items))
        })
    }

    /// Assign `value`, already computed, to `target`.
    pub(super) fn assign(
        &mut self,
        pc: usize,
        target: Expr,
        value: Expr,
        next: usize,
    ) -> Step<usize> {
        let first = (target, value);
        if let Some(next) = self.multiple_assignment(next, Some(&first))? {
            return Ok(next);
        }
        self.declare_all(pc)?;
        self.push_assignment(vec![first.0], vec![first.1]);
        Ok(next)
    }

    fn push_assignment(&mut self, targets: Vec<Expr>, values: Vec<Expr>) {
        self.statements.push(Stmt::Assign { targets, values });
    }

    /// Lower the stores from `pc` as one `a, b = x, y`, if they are one.
    ///
    /// `luac` evaluates every value, then stores them from the last target to the
    /// first. `first` is a store that was lowered on its own before `pc`.
    fn multiple_assignment(
        &mut self,
        pc: usize,
        first: Option<&(Expr, Expr)>,
    ) -> Step<Option<usize>> {
        let base = self.locals.len();
        if self.pending.is_empty() {
            return Ok(None);
        }
        let mut stores = Vec::new();
        let mut best = None;
        let mut next = pc;
        while let Some(reads) = self.store_reads(next) {
            // Only the last value can skip the stack, and it is stored first.
            let is_last_target = stores.is_empty() && first.is_none();
            if !is_last_target && (reads.value.is_none() || self.code.is_target(next)) {
                break;
            }
            stores.push((next, reads));
            next = self.code.next(next);
            let count = stores.len() + usize::from(first.is_some());
            if let Some((lowest, kept)) = self.assignment_base(&stores, first.map(|(name, _)| name))
                && (count > 1 || kept.is_some())
            {
                best = Some((stores.len(), lowest, kept, next));
                if lowest == base {
                    break;
                }
            }
        }
        let Some((count, lowest, kept, next)) = best else {
            return Ok(None);
        };
        stores.truncate(count);
        if lowest > base {
            self.declare_through(pc, lowest - 1)?;
        }
        if self.locals.len() != lowest {
            return Ok(None);
        }

        let unread = self
            .pending
            .split_off(self.pending.len() - self.unread_count());
        let mut taken = (lowest..)
            .zip(std::mem::take(&mut self.pending))
            .collect::<Taken>();
        let mut targets = Vec::new();
        let mut values = Vec::new();
        for (store, reads) in stores.iter().rev() {
            targets.push(self.store_target(*store, &taken)?);
            values.push(self.store_value(*store, reads, &mut taken)?);
        }
        values.extend(unread);
        let mut values = expressions(pc, values, Truncated::Bare)?;
        if let Some((target, value)) = first {
            targets.push(target.clone());
            values.push(value.clone());
        }
        if let Some(kept) = kept {
            targets.push(kept.clone());
            values.push(kept);
        }
        self.push_assignment(targets, values);
        Ok(Some(next))
    }

    /// Registers the store at `pc` reads from the stack, if it is a store.
    fn store_reads(&self, pc: usize) -> Option<StoreReads> {
        let code = &self.code;
        if pc >= code.len() || !code.is_reachable(pc) {
            return None;
        }
        let pending = |operand| match operand {
            Operand::Reg(reg) if !self.is_local(reg) && !self.is_variable(reg) => Some(reg),
            _ => None,
        };
        let value = match code.op(pc) {
            Op::SetGlobal | Op::SetUpval => Operand::Reg(code.a(pc)),
            // A temporary only moves down into a local.
            Op::Move if code.a(pc) < self.top() && code.a(pc) < code.b(pc) => {
                Operand::Reg(code.b(pc))
            }
            Op::Move if self.is_local(code.a(pc)) => Operand::Reg(code.b(pc)),
            Op::SetTable => self.operand(code.c(pc)),
            _ => return None,
        };
        let target = if code.op(pc) == Op::SetTable {
            [Operand::Reg(code.a(pc)), self.operand(code.b(pc))]
                .into_iter()
                .filter_map(pending)
                .collect()
        } else {
            Vec::new()
        };
        Some(StoreReads {
            target,
            value: pending(value),
        })
    }

    /// The lowest register `stores` read, if they read the top of the stack the way
    /// one assignment does. `first` is the last target when it is stored already.
    ///
    /// Also returns a local that the assignment stores to itself, which takes no code.
    fn assignment_base(
        &self,
        stores: &[(usize, StoreReads)],
        first: Option<&Expr>,
    ) -> Option<(usize, Option<Expr>)> {
        let has_first = first.is_some();
        let values = stores
            .iter()
            .rev()
            .filter_map(|(_, reads)| reads.value.as_ref());
        let mut copies = Vec::new();
        let mut registers = Vec::new();
        let mut kept = None;
        for (at, (_, reads)) in stores.iter().enumerate().rev() {
            for reg in &reads.target {
                let Some(local) = self.copied_local(*reg) else {
                    registers.push(*reg);
                    continue;
                };
                // `v.f, v = x, y` copies `v` first, for every target that reads it.
                let is_local = |target: &Expr| match (target, local) {
                    (Expr::Name(target), Expr::Name(local)) => target.same_binding(local),
                    _ => false,
                };
                let is_assigned = first.is_some_and(is_local)
                    || stores[..at].iter().any(|(pc, _)| {
                        self.code.op(*pc) == Op::Move
                            && self
                                .read_local(*pc, self.code.a(*pc))
                                .is_ok_and(|target| is_local(&target))
                    });
                if is_assigned || kept.as_ref().is_some_and(is_local) {
                    copies.push(*reg);
                } else if self.has_scopes && !has_first && kept.is_none() {
                    // `v.f, v = x, v` leaves `v` as it is.
                    kept = Some(local.clone());
                    copies.push(*reg);
                } else if self.has_scopes {
                    return None;
                }
                // Any other copy is a local of its own.
            }
        }
        if kept.is_some() && stores.first()?.1.value.is_none() {
            return None;
        }
        registers.extend(values);
        let is_ascending = registers.is_sorted_by(|left, right| left < right);
        registers.extend(&copies);
        registers.sort_unstable();
        registers.dedup();
        let lowest = *registers.first()?;
        let unread = self.unread_count();
        if !is_ascending
            || registers != (lowest..self.top() - unread).collect::<Vec<_>>()
            || unread > 0 && has_first
        {
            return None;
        }
        let writes_below = |pc: usize| self.code.op(pc) != Op::Move || self.code.a(pc) < lowest;
        if !stores.iter().all(|(pc, _)| writes_below(*pc)) {
            return None;
        }
        let slots = &self.pending[lowest - self.locals.len()..];
        let all_temporary = registers.iter().zip(slots).all(|(reg, slot)| {
            let uses = copies.iter().filter(|copy| *copy == reg).count();
            if uses > 1 {
                return self.read_count(*reg, slot) == Some(uses);
            }
            matches!(slot.value, Value::Results { .. })
                && (self.has_scopes || self.read_count(*reg, slot) == Some(1))
                || self.is_temporary(*reg)
        });
        if !all_temporary || !self.results_end_the_list(stores, lowest, has_first) {
            return None;
        }
        // `local t = f(); x = y; z = t` stores the same way as `z, x = f(), y`.
        let first_reads_stack = !has_first
            && stores
                .first()
                .is_some_and(|(_, reads)| reads.value.is_some() || !reads.target.is_empty());
        let is_plain = |slot: &Slot| {
            matches!(
                slot.value,
                Value::Results { .. }
                    | Value::Expr(
                        Expr::Nil
                            | Expr::True
                            | Expr::False
                            | Expr::Number(_)
                            | Expr::Integer(_)
                            | Expr::Str(_)
                            | Expr::Name(_)
                    )
            )
        };
        (self.has_scopes || first_reads_stack || slots.iter().all(is_plain))
            .then_some(lowest)
            .filter(|lowest| {
                stores
                    .last()
                    .is_some_and(|(pc, _)| self.is_freed(*pc, *lowest))
            })
            .map(|lowest| (lowest, kept))
    }

    /// The number of values on top of the stack that nothing reads, such as `z` in
    /// `a, b = x, y, z`.
    fn unread_count(&self) -> usize {
        let first = self.locals.len();
        self.pending
            .iter()
            .enumerate()
            .rev()
            .take_while(|(index, slot)| {
                matches!(slot.value, Value::Expr(_))
                    && self.read_count(first + index, slot) == Some(0)
            })
            .count()
    }

    /// Return whether the pending value in `reg` is read more than once, which only a
    /// variable or the copy of one is.
    fn is_variable(&self, reg: usize) -> bool {
        self.slot(reg).is_some_and(|slot| {
            matches!(slot.value, Value::Expr(_) | Value::Table(_))
                && !self.is_local_copy(reg)
                && self.read_count(reg, slot) != Some(1)
        })
    }

    /// Return whether the pending value in `reg` is a plain copy of a local.
    pub(super) fn is_local_copy(&self, reg: usize) -> bool {
        self.copied_local(reg).is_some()
    }

    /// The local that the pending value in `reg` is a plain copy of.
    fn copied_local(&self, reg: usize) -> Option<&Expr> {
        match &self.slot(reg)?.value {
            Value::Expr(value @ Expr::Name(name)) => self
                .locals
                .iter()
                .any(|local| local.name.same_binding(name))
                .then_some(value),
            _ => None,
        }
    }

    /// How often the value in `slot` is read, unless a closure captures it.
    fn read_count(&self, reg: usize, slot: &Slot) -> Option<usize> {
        let reads = self
            .flow
            .reads_from(&self.code, self.table, slot.after, reg);
        (!reads.captured).then_some(reads.pcs.len())
    }

    /// Return whether several results of one call are whole and last among the values.
    fn results_end_the_list(
        &self,
        stores: &[(usize, StoreReads)],
        lowest: usize,
        has_first: bool,
    ) -> bool {
        let slots = &self.pending[lowest - self.locals.len()..];
        let Some(first) = slots
            .iter()
            .position(|slot| matches!(slot.value, Value::Results { .. }))
        else {
            return true;
        };
        let whole = slots[first..]
            .iter()
            .enumerate()
            .all(|(at, slot)| matches!(slot.value, Value::Results { index, .. } if index == at));
        let trailing = stores
            .iter()
            .take_while(|(_, reads)| reads.value.is_some())
            .count();
        whole && !has_first && trailing >= slots.len() - first
    }

    fn store_target(&self, pc: usize, taken: &Taken) -> Step<Expr> {
        let code = &self.code;
        match code.op(pc) {
            Op::SetGlobal => Ok(Expr::Global(self.constant_name(code.bx(pc))?)),
            Op::SetUpval => self.upvalue(pc, code.b(pc)),
            Op::Move => self.read_local(pc, code.a(pc)),
            _ => {
                let read = |operand| match operand {
                    Operand::Reg(reg) => match taken.get(&reg) {
                        Some(slot) => finish(pc, slot.value.clone()),
                        None => self.read_local(pc, reg),
                    },
                    Operand::Constant(constant) => self.constant(constant),
                };
                let object = read(Operand::Reg(code.a(pc)))?;
                let key = read(self.operand(code.b(pc)))?;
                Ok(index(object, key))
            }
        }
    }

    fn store_value(&self, pc: usize, reads: &StoreReads, taken: &mut Taken) -> Step<Slot> {
        let code = &self.code;
        if let Some(reg) = reads.value {
            return match taken.remove(&reg) {
                Some(slot) => Ok(slot),
                None => unsupported(pc, "assigned value is missing"),
            };
        }
        let operand = match code.op(pc) {
            Op::SetTable => self.operand(code.c(pc)),
            Op::Move => Operand::Reg(code.b(pc)),
            _ => Operand::Reg(code.a(pc)),
        };
        let value = match operand {
            Operand::Reg(reg) => self.read_local(pc, reg)?,
            Operand::Constant(constant) => self.constant(constant)?,
        };
        Ok(Slot {
            value: Value::Expr(value),
            after: pc,
            order: 0,
        })
    }

    /// Take statements lowered since the enclosing block started.
    pub(super) fn take_block(&mut self, outer: Vec<Stmt>) -> Block {
        Block::new(std::mem::replace(&mut self.statements, outer))
    }
}

/// `object.key` when the key is an identifier, `object[key]` otherwise.
fn index(object: Expr, key: Expr) -> Expr {
    match key {
        Expr::Str(name) if is_valid_identifier(&name) => Expr::Field {
            obj: Box::new(object),
            name: Name::new(name),
        },
        key => Expr::Index {
            obj: Box::new(object),
            key: Box::new(key),
        },
    }
}

const fn arithmetic(op: Op) -> Option<BinOp> {
    Some(match op {
        Op::Add => BinOp::Add,
        Op::Sub => BinOp::Sub,
        Op::Mul => BinOp::Mul,
        Op::Div => BinOp::Div,
        Op::Mod => BinOp::Mod,
        Op::Pow => BinOp::Pow,
        _ => return None,
    })
}

pub(super) fn binary(op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
    Expr::Binary {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
    }
}
