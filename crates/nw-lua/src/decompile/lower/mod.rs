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

use crate::{
    LuaError,
    bytecode::{OpcodeTable, SemanticOp as Op},
    chunk::Proto,
};

use super::ast::{Block, Expr, FuncBody, FunctionId, IMPLICIT_ARG, Name, Stmt, block_shape};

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
/// `is_vararg` bit of a function that fills `arg`, which one using `...` does not.
const NEEDS_ARG: u8 = 4;

/// How deep blocks and expressions can nest, all functions around them included.
///
/// Every pass over the tree recurses, on the stack [`crate::big_stack`] gives it.
pub(super) const MAX_DEPTH: usize = 4_000;

/// What every function of a chunk shares.
struct Chunk<'a> {
    table: &'a OpcodeTable,
    globals: Rc<HashSet<BString>>,
}

/// Lower the main function of a chunk.
pub(super) fn lower_chunk(proto: &Proto, table: &OpcodeTable) -> Result<Block, LuaError> {
    let chunk = Chunk {
        table,
        globals: Rc::new(names::global_names(proto, table)),
    };
    let main = lower_function(&chunk, proto, FunctionId::root(), &[], 0)?;
    Ok(main.body)
}

/// Lower one function and the functions inside it.
///
/// `captured` names its upvalues in the enclosing function, and `depth` is where in the
/// tree it goes.
fn lower_function(
    chunk: &Chunk<'_>,
    proto: &Proto,
    function: FunctionId,
    captured: &[Name],
    depth: usize,
) -> Result<FuncBody, LuaError> {
    let Lowered { mut body, closures } = lower_code(chunk, proto, &function, captured)?;
    // Only now is it settled how this function reads, so each one inside it is lowered
    // once.
    let (own_depth, missing) = block_shape(&mut body.body);
    if depth + own_depth > MAX_DEPTH {
        return Err(too_deep());
    }
    for (child, child_depth) in missing {
        let closure = child.closure.and_then(|pc| closures.get(&pc));
        let Some((index, captured)) = closure else {
            return Err(LuaError::Unsupported(
                "closure was never lowered".to_string(),
            ));
        };
        *child = lower_function(
            chunk,
            &proto.protos[*index],
            function.child(*index),
            captured,
            depth + child_depth,
        )?;
    }
    Ok(body)
}

fn too_deep() -> LuaError {
    LuaError::Unsupported(format!("code nests more than {MAX_DEPTH} levels deep"))
}

/// A function whose inner functions are not lowered yet.
struct Lowered {
    body: FuncBody,
    closures: Closures,
}

/// The prototype and the captured names of the `CLOSURE` at each pc.
type Closures = HashMap<usize, (usize, Vec<Name>)>;

/// Lower the instructions of one function.
fn lower_code(
    chunk: &Chunk<'_>,
    proto: &Proto,
    function: &FunctionId,
    captured: &[Name],
) -> Result<Lowered, LuaError> {
    let table = chunk.table;
    let code = Rc::new(Code::new(proto, table)?);
    let registers = usize::from(proto.max_stack).max(usize::from(proto.num_params));
    let flow = Rc::new(Flow::new(&code, table, registers));
    let attempt = |has_scopes, hints: &Hints| {
        let names = Names::new(proto, function.clone(), Rc::clone(&chunk.globals), captured);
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
            declared: 0,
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
            closures: HashMap::new(),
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
    fn function(mut self) -> Step<Lowered> {
        let mut params = self.names.params().to_vec();
        if self.proto.is_vararg & HAS_ARG_TABLE != 0 {
            params.push(Name::new(IMPLICIT_ARG));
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
        self.declared = self.locals.len();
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
        // `local x = 1, ...` takes no value from `...`, yet makes `arg` nil.
        let arg = usize::from(self.proto.num_params);
        let reads_lost_varargs = self.proto.is_vararg & (HAS_ARG_TABLE | NEEDS_ARG)
            == HAS_ARG_TABLE
            && self.flow.is_live(0, arg)
            && !(0..self.code.len()).any(|pc| {
                self.code.is_reachable(pc) && self.code.op(pc) == Op::VarArg && self.code.b(pc) != 1
            });
        let mut statements = self.statements;
        if reads_lost_varargs {
            let varargs = Stmt::Local {
                names: vec![self.names.local(arg + 1)],
                attribs: Vec::new(),
                values: vec![Expr::VarArg],
            };
            statements.insert(0, Stmt::Do(Block::new(vec![varargs])));
        }
        Ok(Lowered {
            body: FuncBody::new(
                self.names.params().to_vec(),
                self.proto.is_vararg & IS_VARARG != 0,
                Block::new(statements),
            ),
            closures: self.closures,
        })
    }
}
