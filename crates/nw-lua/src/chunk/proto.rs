//! Lua 5.1 function prototype parsing.

use bstr::BString;

use crate::{LuaError, version::LuaTarget};

use super::{Constant, Header, LocVar, Proto, UpvalDesc, reader::ByteReader};

const LUA_TNIL: u8 = 0;
const LUA_TBOOLEAN: u8 = 1;
const LUA_TNUMBER: u8 = 3;
const LUA_TSTRING: u8 = 4;

/// How deep `luac` lets functions nest (`LUAI_MAXCCALLS`).
const MAX_NESTING: usize = 200;

/// Parse the root prototype for a chunk.
///
/// # Errors
///
/// Returns [`LuaError`] when the prototype tree is truncated or malformed.
pub fn parse_root(reader: &mut ByteReader<'_>, header: &Header) -> Result<Proto, LuaError> {
    match header.version {
        LuaTarget::V51 => parse_proto_51(reader, None, 0),
    }
}

fn parse_proto_51(
    reader: &mut ByteReader<'_>,
    parent_source: Option<&BString>,
    depth: usize,
) -> Result<Proto, LuaError> {
    let source = match reader.read_string_opt()? {
        Some(source) => source,
        None => parent_source.cloned().unwrap_or_default(),
    };
    let line_defined = reader.read_int()?;
    let last_line_defined = reader.read_int()?;
    let nups = reader.read_byte()?;
    let num_params = reader.read_byte()?;
    let is_vararg = reader.read_byte()?;
    let max_stack = reader.read_byte()?;

    let code = parse_code(reader)?;
    let constants = parse_constants(reader)?;
    let protos = parse_sub_protos(reader, &source, depth)?;
    let line_info = parse_line_info(reader)?;
    let loc_vars = parse_loc_vars(reader)?;
    let upvalues = parse_upvalue_names(reader, nups)?;

    Ok(Proto {
        source,
        line_defined,
        last_line_defined,
        code,
        line_info,
        constants,
        upvalues,
        protos,
        loc_vars,
        nups,
        max_stack,
        num_params,
        is_vararg,
        version: LuaTarget::V51,
    })
}

fn parse_code(reader: &mut ByteReader<'_>) -> Result<Vec<u32>, LuaError> {
    let count = read_count(reader, "code")?;
    let mut code = with_capacity(reader, count);
    for _ in 0..count {
        code.push(reader.read_instruction()?);
    }
    Ok(code)
}

fn parse_constants(reader: &mut ByteReader<'_>) -> Result<Vec<Constant>, LuaError> {
    let count = read_count(reader, "constants")?;
    let mut constants = with_capacity(reader, count);
    for index in 0..count {
        let tag = reader.read_byte()?;
        let constant = match tag {
            LUA_TNIL => Constant::Nil,
            LUA_TBOOLEAN => Constant::Boolean(reader.read_byte()? != 0),
            LUA_TNUMBER => Constant::Number(reader.read_number()?),
            LUA_TSTRING => Constant::Str(reader.read_string()?),
            _ => {
                return Err(LuaError::Malformed(format!(
                    "unknown constant tag {tag} at index {index}"
                )));
            }
        };
        constants.push(constant);
    }
    Ok(constants)
}

fn parse_sub_protos(
    reader: &mut ByteReader<'_>,
    parent_source: &BString,
    depth: usize,
) -> Result<Vec<Proto>, LuaError> {
    let count = read_count(reader, "nested protos")?;
    if count > 0 && depth == MAX_NESTING {
        return Err(LuaError::Malformed(format!(
            "functions are nested more than {MAX_NESTING} deep"
        )));
    }
    let mut protos = with_capacity(reader, count);
    for _ in 0..count {
        protos.push(parse_proto_51(reader, Some(parent_source), depth + 1)?);
    }
    Ok(protos)
}

fn parse_line_info(reader: &mut ByteReader<'_>) -> Result<Vec<i32>, LuaError> {
    let count = read_count(reader, "line info")?;
    let mut line_info = with_capacity(reader, count);
    for _ in 0..count {
        line_info.push(reader.read_int()?);
    }
    Ok(line_info)
}

fn parse_loc_vars(reader: &mut ByteReader<'_>) -> Result<Vec<LocVar>, LuaError> {
    let count = read_count(reader, "local variables")?;
    let mut loc_vars = with_capacity(reader, count);
    for _ in 0..count {
        loc_vars.push(LocVar {
            name: reader.read_string()?,
            start_pc: reader.read_int()?,
            end_pc: reader.read_int()?,
        });
    }
    Ok(loc_vars)
}

fn parse_upvalue_names(reader: &mut ByteReader<'_>, nups: u8) -> Result<Vec<UpvalDesc>, LuaError> {
    let count = read_count(reader, "upvalue names")?;
    let mut upvalues = with_capacity(reader, count);
    for _ in 0..count {
        upvalues.push(UpvalDesc {
            name: reader.read_string()?,
            ..UpvalDesc::default()
        });
    }
    upvalues.resize_with(usize::from(nups).max(count), UpvalDesc::default);
    Ok(upvalues)
}

/// Reserve room for `count` items, but never for more than the rest of the input could
/// describe: a damaged count must not decide how much memory to ask for.
fn with_capacity<T>(reader: &ByteReader<'_>, count: usize) -> Vec<T> {
    Vec::with_capacity(count.min(reader.remaining() / size_of::<T>().max(1)))
}

fn read_count(reader: &mut ByteReader<'_>, field: &str) -> Result<usize, LuaError> {
    let count = reader.read_int()?;
    if count < 0 {
        return Err(LuaError::Malformed(format!(
            "negative {field} count {count}"
        )));
    }
    usize::try_from(count)
        .map_err(|_| LuaError::Malformed(format!("{field} count {count} does not fit in usize")))
}
