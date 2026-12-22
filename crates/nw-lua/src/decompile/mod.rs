//! Decompilation of Lua 5.1 prototypes into the compact decompiler IR.

use crate::{LuaError, big_stack, bytecode::OpcodeTable, chunk::Proto};

pub mod ast;
pub mod identifier;
pub mod idiomatic;
mod lower;

/// Controls optional AST cleanup after lowering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecompOptions {
    /// Apply the idiomatic AST cleanup pass.
    pub idiomatic: bool,
}

impl DecompOptions {
    /// Options for the default user-facing decompiler output.
    #[must_use]
    pub const fn idiomatic() -> Self {
        Self { idiomatic: true }
    }

    /// Options for bytecode-structure-preserving core output.
    #[must_use]
    pub const fn core() -> Self {
        Self { idiomatic: false }
    }
}

impl Default for DecompOptions {
    fn default() -> Self {
        Self::idiomatic()
    }
}

/// Reconstruct a Lua source block for one prototype.
///
/// # Errors
///
/// Returns [`LuaError::Malformed`] for damaged bytecode and
/// [`LuaError::Unsupported`] for code no Lua 5.1 source compiles to.
pub fn decompile_proto(proto: &Proto, table: &OpcodeTable) -> Result<ast::Block, LuaError> {
    decompile_proto_with_options(proto, table, DecompOptions::default())
}

/// Reconstruct a Lua source block with explicit decompile options.
///
/// # Errors
///
/// Returns [`LuaError::Malformed`] for damaged bytecode and
/// [`LuaError::Unsupported`] for code no Lua 5.1 source compiles to.
pub fn decompile_proto_with_options(
    proto: &Proto,
    table: &OpcodeTable,
    options: DecompOptions,
) -> Result<ast::Block, LuaError> {
    decompile_proto_with_options_and_module_stem(proto, table, options, None)
}

/// Reconstruct a Lua source block with an optional file-stem fallback.
///
/// # Errors
///
/// Returns [`LuaError::Malformed`] for damaged bytecode and
/// [`LuaError::Unsupported`] for code no Lua 5.1 source compiles to.
pub fn decompile_proto_with_options_and_module_stem(
    proto: &Proto,
    table: &OpcodeTable,
    options: DecompOptions,
    fallback_module_stem: Option<&str>,
) -> Result<ast::Block, LuaError> {
    big_stack::run(|| decompile_proto_here(proto, table, options, fallback_module_stem))
}

/// [`decompile_proto_with_options_and_module_stem`] on the current stack.
pub(crate) fn decompile_proto_here(
    proto: &Proto,
    table: &OpcodeTable,
    options: DecompOptions,
    fallback_module_stem: Option<&str>,
) -> Result<ast::Block, LuaError> {
    let block = lower::lower_chunk(proto, table)?;
    if options.idiomatic {
        Ok(idiomatic::clean(
            block,
            idiomatic::context_for_proto_with_fallback(proto, fallback_module_stem),
        ))
    } else {
        Ok(block)
    }
}
