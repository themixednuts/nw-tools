//! Turns Lua 5.1 bytecode into statements by undoing what `luac` does.
//!
//! `luac` compiles in one pass, so each instruction sequence comes from few source
//! shapes. Lowering replays a function's instructions in order:
//!
//! - [`code`] decodes and checks instructions and resolves jumps.
//! - [`flow`] finds the reads each register value reaches.
//! - [`regions`] finds the code of `and`/`or`/comparison values.
//! - [`stack`] tracks which register is a local and which holds a temporary.
//! - [`instructions`] lowers what computes, calls and stores.
//! - [`control`] lowers jumps and tests to `if`, `break` and conditions.
//! - [`loops`] lowers `while`, `repeat` and `for`.
//! - [`values`] lowers `and`, `or` and comparisons whose value is kept.
//! - [`short_circuit`] rebuilds `and` and `or` from jumps.
//! - [`names`] names parameters, locals and upvalues.
//! - [`hints`] remembers what a failed attempt showed.
//!
//! Code that no Lua 5.1 source compiles to is an error, not a guess.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use bstr::BString;

use crate::{LuaError, bytecode::OpcodeTable, chunk::Proto};

use super::ast::{Block, FuncBody, FunctionId, Name};

mod code;
mod control;
mod flow;
mod hints;
mod instructions;
mod loops;
mod names;
mod regions;
mod short_circuit;
mod stack;
mod values;

use code::Code;
use flow::Flow;
use hints::Hints;
use names::Names;
use regions::ValueRegions;
use stack::{Local, Machine, Step, Stop, Value};

pub(super) use short_circuit::negate;

/// `is_vararg` bit of a function with a hidden `arg` table parameter.
const HAS_ARG_TABLE: u8 = 1;
/// `is_vararg` bit of a function declared with `...`.
const IS_VARARG: u8 = 2;

/// Lower the main function of a chunk.
pub(super) fn lower_chunk(proto: &Proto, table: &OpcodeTable) -> Result<Block, LuaError> {
    let globals = Rc::new(names::global_names(proto, table));
    let main = lower_function(proto, table, FunctionId::root(), &globals, &[])?;
    Ok(main.body)
}

/// Lower one function. `captured` names its upvalues in the enclosing function.
fn lower_function(
    proto: &Proto,
    table: &OpcodeTable,
    function: FunctionId,
    globals: &Rc<HashSet<BString>>,
    captured: &[Name],
) -> Result<FuncBody, LuaError> {
    let code = Rc::new(Code::new(proto, table)?);
    let registers = usize::from(proto.max_stack).max(usize::from(proto.num_params));
    let flow = Rc::new(Flow::new(&code, table, registers));
    let attempt = |has_scopes, hints: &Hints| {
        let names = Names::new(proto, function.clone(), Rc::clone(globals), captured);
        let is_declared = |pc, reg| {
            has_scopes
                && names
                    .debug_locals()
                    .any(|local| (local.start, local.reg) == (pc, reg))
        };
        let machine = Machine {
            proto,
            table,
            code: Rc::clone(&code),
            flow: Rc::clone(&flow),
            regions: ValueRegions::new(&code, &flow, is_declared),
            names,
            has_scopes,
            locals: Vec::new(),
            pending: Vec::new(),
            statements: Vec::new(),
            depth: 0,
            loops: Vec::new(),
            frames: Vec::new(),
            hints,
            speculation: None,
            capture: None,
            dropped_locals: None,
            settled: 0,
            dropped_from: usize::MAX,
            discarded: None,
            children: HashMap::new(),
            order: 0,
            newest_declared: 0,
        };
        machine.function()
    };
    let lower = |has_scopes| {
        let mut hints = Hints::default();
        loop {
            match attempt(has_scopes, &hints) {
                Err(Stop::Retry { hint, error }) => {
                    tracing::debug!(line = proto.line_defined, ?hint, %error, "lowering again");
                    if !hints.insert(hint) {
                        return Err(Stop::Failed(error));
                    }
                }
                lowered => return lowered,
            }
        }
    };
    let has_debug_info = !proto.loc_vars.is_empty() || !proto.line_info.is_empty();
    let lowered = match lower(has_debug_info) {
        // Debug information can be damaged or disagree with the code.
        Err(Stop::Failed(LuaError::Unsupported(_))) if has_debug_info => lower(false),
        lowered => lowered,
    };
    lowered.map_err(|stop| match stop {
        Stop::Failed(error) | Stop::Retry { error, .. } => error,
        Stop::NotAnExpression => {
            LuaError::Unsupported("statement inside an expression".to_string())
        }
    })
}

impl Machine<'_> {
    fn function(mut self) -> Step<FuncBody> {
        let mut params = self.names.params().to_vec();
        if self.proto.is_vararg & HAS_ARG_TABLE != 0 {
            params.push(Name::new("arg"));
        }
        self.locals.extend(params.into_iter().map(|name| {
            Rc::new(Local {
                name,
                captured: Cell::new(false),
                depth: 0,
                statement: None,
                scope_end: None,
            })
        }));
        if !self.has_scopes {
            // `local x` at the start of a function compiles to nothing.
            let registers = usize::from(self.proto.max_stack);
            let unset = (self.top()..registers)
                .rev()
                .find(|reg| self.flow.is_live(0, *reg));
            while unset.is_some_and(|last| self.top() <= last) {
                self.push(Value::Unset, 0);
            }
        }
        // Every function ends with a RETURN its source does not have.
        self.run(0..self.code.len() - 1)?;
        Ok(FuncBody::new(
            self.names.params().to_vec(),
            self.proto.is_vararg & IS_VARARG != 0,
            Block::new(self.statements),
        ))
    }
}
