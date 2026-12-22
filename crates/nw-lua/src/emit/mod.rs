//! Lua source materialization through `full_moon` and `stylua`.

mod builder;
mod lower;
mod validate;

#[cfg(test)]
mod tests;

use full_moon::LuaVersion;
use stylua_lib::{Config, OutputVerification, format_ast};

use crate::{LuaError, big_stack, decompile};

pub use lower::lower_block;

/// Emits formatted Lua source from a compact decompiler IR block.
///
/// # Errors
///
/// Returns [`LuaError`] if the raw or formatted Lua fails to parse, or if
/// StyLua rejects the emitted source.
pub fn to_source(block: &decompile::ast::Block) -> Result<String, LuaError> {
    big_stack::run(|| to_source_here(block))
}

/// [`to_source`] on the current stack.
pub(crate) fn to_source_here(block: &decompile::ast::Block) -> Result<String, LuaError> {
    validate::block(block)?;
    let lowered = full_moon::parse("")
        .map_err(|errors| emit_error("failed to initialize emitted Lua AST", &errors))?
        .with_nodes(lower_block(block))
        .update_positions();
    let formatted = format_ast(lowered, Config::default(), None, OutputVerification::None)
        .map_err(|error| LuaError::Emit(format!("stylua rejected emitted Lua: {error}")))?
        .to_string();
    // `goto` is a name in Lua 5.1 and a keyword since.
    full_moon::parse_fallible(&formatted, LuaVersion::lua51())
        .into_result()
        .or_else(|_| full_moon::parse(&formatted))
        .map_err(|errors| emit_error("formatted stylua output did not parse", &errors))?;
    Ok(formatted)
}

fn emit_error(message: &str, errors: &[full_moon::Error]) -> LuaError {
    LuaError::Emit(format!("{message}: {errors:#?}"))
}
