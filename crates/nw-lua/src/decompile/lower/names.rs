//! Names for parameters, locals and upvalues.
//!
//! Debug names win. A stripped chunk gets `a{register}` for parameters,
//! `l{register}` for locals and `u{index}` for upvalues nothing names.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use bstr::BString;

use crate::{
    bytecode::{OpcodeTable, SemanticOp as Op},
    chunk::{Constant, Proto},
    decompile::{
        ast::{BindingId, FunctionId, Name},
        identifier::is_valid_identifier,
    },
};

/// One `local` the debug information describes.
#[derive(Debug, Clone)]
pub(super) struct DebugLocal {
    pub(super) index: usize,
    pub(super) reg: usize,
    pub(super) name: Option<Name>,
    pub(super) start: usize,
    pub(super) end: usize,
}

/// Names of one function.
#[derive(Debug)]
pub(super) struct Names {
    function: FunctionId,
    globals: Rc<HashSet<BString>>,
    used: HashSet<BString>,
    by_register: HashMap<usize, BString>,
    params: Vec<Name>,
    upvalues: Vec<Name>,
    debug_locals: Vec<DebugLocal>,
    /// Debug locals a declaration already names, by index.
    declared: HashSet<usize>,
    bindings: usize,
}

impl Names {
    /// Name everything `proto` takes in. `captured` holds the enclosing function's
    /// names for the upvalues.
    pub(super) fn new(
        proto: &Proto,
        function: FunctionId,
        globals: Rc<HashSet<BString>>,
        captured: &[Name],
    ) -> Self {
        let upvalues = (0..usize::from(proto.nups).max(captured.len()))
            .map(|index| {
                captured
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| upvalue_name(proto, &function, index))
            })
            .collect::<Vec<_>>();
        let mut names = Self {
            globals,
            used: upvalues.iter().map(|name| name.0.clone()).collect(),
            by_register: HashMap::new(),
            params: Vec::new(),
            upvalues,
            debug_locals: debug_locals(proto),
            declared: HashSet::new(),
            bindings: 0,
            function,
        };
        for local in &names.debug_locals {
            if let Some(name) = &local.name
                && local.index >= usize::from(proto.num_params)
            {
                names.used.insert(name.0.clone());
            }
        }
        for reg in 0..usize::from(proto.num_params) {
            let name = names.param(proto, reg);
            names.used.insert(name.0.clone());
            names.params.push(name);
        }
        names
    }

    pub(super) fn params(&self) -> &[Name] {
        &self.params
    }

    pub(super) fn upvalues(&self) -> &[Name] {
        &self.upvalues
    }

    pub(super) fn upvalue(&self, index: usize) -> Option<&Name> {
        self.upvalues.get(index)
    }

    /// The locals debug information describes that nothing has declared yet.
    pub(super) fn debug_locals(&self) -> impl Iterator<Item = &DebugLocal> {
        self.debug_locals
            .iter()
            .filter(|local| !self.declared.contains(&local.index))
    }

    pub(super) fn child(&self, index: usize) -> FunctionId {
        self.function.child(index)
    }

    pub(super) fn globals(&self) -> &Rc<HashSet<BString>> {
        &self.globals
    }

    /// Return whether `name` also names a global somewhere in the chunk.
    pub(super) fn is_global(&self, name: &Name) -> bool {
        self.globals.contains(&name.0)
    }

    /// Name a new local in `reg`. Locals that reuse a register share its spelling.
    pub(super) fn local(&mut self, reg: usize) -> Name {
        let spelling = if let Some(spelling) = self.by_register.get(&reg) {
            spelling.clone()
        } else {
            let spelling = self.unused(&format!("l{reg}"));
            self.used.insert(spelling.clone());
            self.by_register.insert(reg, spelling.clone());
            spelling
        };
        self.bindings += 1;
        Name::synthetic(spelling).with_binding(BindingId::synthetic(&self.function, self.bindings))
    }

    /// Name the local `debug` describes.
    pub(super) fn debug_local(&mut self, debug: &DebugLocal) -> Name {
        self.declared.insert(debug.index);
        match &debug.name {
            Some(name) => name
                .clone()
                .with_binding(BindingId::debug_local(&self.function, debug.index)),
            None => self.local(debug.reg),
        }
    }

    fn param(&self, proto: &Proto, reg: usize) -> Name {
        let debug_name = proto
            .loc_vars
            .get(reg)
            .filter(|local| is_valid_identifier(&local.name))
            .map(|local| debug_name(local.name.clone()));
        let is_captured = |name: &Name| self.upvalues.iter().any(|upvalue| upvalue.0 == name.0);
        let name = match debug_name {
            Some(name) if !is_captured(&name) => name,
            None if !is_captured(&Name::from(format!("a{reg}"))) => {
                Name::synthetic(self.unused(&format!("a{reg}")))
            }
            _ => Name::synthetic(self.unused(&format!("arg{reg}"))),
        };
        name.with_binding(BindingId::debug_local(&self.function, reg))
    }

    fn unused(&self, base: &str) -> BString {
        let is_free = |name: &BString| !self.used.contains(name) && !self.globals.contains(name);
        let base_name = BString::from(base);
        if is_free(&base_name) {
            return base_name;
        }
        (2_usize..)
            .map(|suffix| BString::from(format!("{base}_{suffix}")))
            .find(is_free)
            .unwrap_or(base_name)
    }
}

/// Collect the global names `proto` and the functions inside it use.
pub(super) fn global_names(proto: &Proto, table: &OpcodeTable) -> HashSet<BString> {
    let mut names = HashSet::new();
    let mut pending = vec![proto];
    while let Some(proto) = pending.pop() {
        names.extend(proto.code.iter().filter_map(|raw| {
            let instruction = table.decode(*raw);
            if !matches!(instruction.op, Op::GetGlobal | Op::SetGlobal) {
                return None;
            }
            match proto.constants.get(usize::try_from(instruction.bx).ok()?)? {
                Constant::Str(name) => Some(name.clone()),
                _ => None,
            }
        }));
        pending.extend(&proto.protos);
    }
    names
}

fn upvalue_name(proto: &Proto, function: &FunctionId, index: usize) -> Name {
    proto
        .upvalues
        .get(index)
        .filter(|upvalue| is_valid_identifier(&upvalue.name))
        .map_or_else(
            || Name::from(format!("u{index}")),
            |upvalue| debug_name(upvalue.name.clone()),
        )
        .with_binding(BindingId::upvalue(function, index))
}

fn debug_locals(proto: &Proto) -> Vec<DebugLocal> {
    let mut locals: Vec<DebugLocal> = Vec::new();
    for (index, local) in proto.loc_vars.iter().enumerate() {
        let (Ok(start), Ok(end)) = (
            usize::try_from(local.start_pc),
            usize::try_from(local.end_pc),
        ) else {
            return Vec::new();
        };
        let reg = locals
            .iter()
            .filter(|previous| {
                // A local declared last in its block starts where the block ends.
                previous.end > start
                    || previous.start == start
                    || previous.end == start && start == end
            })
            .count();
        locals.push(DebugLocal {
            index,
            reg,
            name: is_valid_identifier(&local.name).then(|| debug_name(local.name.clone())),
            start,
            end,
        });
    }
    locals
}

impl DebugLocal {
    /// Return whether the compiler made this local for its own use.
    pub(super) fn is_internal(proto: &Proto, index: usize) -> bool {
        proto
            .loc_vars
            .get(index)
            .is_none_or(|local| local.name.first().is_none_or(|byte| *byte == b'('))
    }
}

/// A name from debug information, marked synthetic when a decompiler made it up.
fn debug_name(name: BString) -> Name {
    if is_made_up(&name) {
        Name::synthetic(name)
    } else {
        Name::new(name)
    }
}

fn is_made_up(name: &BString) -> bool {
    ["a", "l", "u", "v", "arg", "up", "k"].iter().any(|prefix| {
        name.strip_prefix(prefix.as_bytes()).is_some_and(|rest| {
            rest.split(|byte| *byte == b'_')
                .all(|part| !part.is_empty() && part.iter().all(u8::is_ascii_digit))
        })
    })
}
