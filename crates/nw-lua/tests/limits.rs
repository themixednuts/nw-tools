//! Code that is damaged, very deep or slow to read must end in source or an error.

use std::fmt::Write;

use nw_lua::{DecompOptions, LuaError, decompile_with_options, ssa_dump};

const MOVE: u32 = 0;
const LOADK: u32 = 1;
const SETGLOBAL: u32 = 7;
const NEWTABLE: u32 = 10;
const ADD: u32 = 12;
const CONCAT: u32 = 21;
const JMP: u32 = 22;
const EQ: u32 = 23;
const TEST: u32 = 26;
const CALL: u32 = 28;
const TAILCALL: u32 = 29;
const RETURN: u32 = 30;
const SETLIST: u32 = 34;
const CLOSURE: u32 = 36;
const VARARG: u32 = 37;

/// Constant 0 as an `RK` operand.
const K0: u32 = 256;

const fn abc(op: u32, a: u32, b: u32, c: u32) -> u32 {
    op | a << 6 | c << 14 | b << 23
}

const fn abx(op: u32, a: u32, bx: u32) -> u32 {
    op | a << 6 | bx << 14
}

fn jump(offset: usize) -> u32 {
    abx(
        JMP,
        0,
        u32::try_from(offset).expect("jump is short") + 131_071,
    )
}

/// A stripped function of `code` with the string `x` as its only constant.
#[derive(Clone)]
struct Function {
    params: u8,
    is_vararg: u8,
    code: Vec<u32>,
    inner: Vec<u8>,
}

impl Function {
    fn new(params: u8, code: &[u32]) -> Self {
        Self {
            params,
            is_vararg: 0,
            code: code.to_vec(),
            inner: 0_u32.to_le_bytes().to_vec(),
        }
    }

    /// The function around `self`, which only makes and returns it.
    fn enclosed(&self) -> Self {
        let mut inner = 1_u32.to_le_bytes().to_vec();
        self.write(&mut inner);
        let code = [
            abx(CLOSURE, 0, 0),
            abc(RETURN, 0, 2, 0),
            abc(RETURN, 0, 1, 0),
        ];
        Self {
            inner,
            ..Self::new(0, &code)
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        let int = |out: &mut Vec<u8>, value: usize| {
            out.extend(u32::try_from(value).expect("count fits").to_le_bytes());
        };
        out.extend(0_u64.to_le_bytes());
        int(out, 0);
        int(out, 0);
        out.extend([0, self.params, self.is_vararg, 60]);
        int(out, self.code.len());
        self.code
            .iter()
            .for_each(|word| out.extend(word.to_le_bytes()));
        int(out, 1);
        out.push(4);
        out.extend(2_u64.to_le_bytes());
        out.extend(b"x\0");
        out.extend(&self.inner);
        (0..3).for_each(|_| int(out, 0));
    }

    fn chunk(&self) -> Vec<u8> {
        let mut bytes = b"\x1bLua\x51\x00\x01\x04\x08\x04\x08\x00".to_vec();
        self.write(&mut bytes);
        bytes
    }

    fn decompile(&self) -> Result<String, LuaError> {
        // Only a function inside the main one can have parameters.
        decompile_with_options(&self.enclosed().chunk(), DecompOptions::core())
    }
}

/// `return a0 + a0 + ...` with `count` additions.
fn sum(count: usize) -> Function {
    let mut code = vec![abc(ADD, 1, 0, 0)];
    code.extend(vec![abc(ADD, 1, 1, 0); count - 1]);
    code.extend([abc(RETURN, 1, 2, 0), abc(RETURN, 0, 1, 0)]);
    Function::new(1, &code)
}

/// `if a0 then x = a0 if a0 then x = a0 ... end end` with `count` levels.
fn nested_ifs(count: usize) -> Function {
    let mut code = Vec::new();
    for level in 0..count {
        let rest = (count - level) * 3 - 2;
        code.extend([abc(TEST, 0, 0, 0), jump(rest), abx(SETGLOBAL, 0, 0)]);
    }
    code.push(abc(RETURN, 0, 1, 0));
    Function::new(1, &code)
}

#[test]
fn long_and_deep_code_decompiles() {
    let source = sum(800).decompile().expect("long sum decompiles");
    assert_eq!(source.matches("a0").count(), 802);
    let source = nested_ifs(300).decompile().expect("nested ifs decompile");
    let ifs = source.split_whitespace().filter(|word| *word == "if");
    assert_eq!(ifs.count(), 300);
}

#[test]
fn code_too_deep_for_the_stack_is_an_error() {
    for function in [sum(6_000), nested_ifs(5_000)] {
        let error = function.decompile().expect_err("code is too deep");
        assert!(matches!(error, LuaError::Unsupported(_)), "{error}");
    }
    let mut nested = Function::new(0, &[abc(RETURN, 0, 1, 0)]);
    for _ in 0..150 {
        nested = nested.enclosed();
    }
    assert!(nested.decompile().is_ok());
    for _ in 0..100 {
        nested = nested.enclosed();
    }
    let error = nested.decompile().expect_err("functions are too deep");
    assert!(matches!(error, LuaError::Malformed(_)), "{error}");
}

#[test]
fn ssa_of_long_code_does_not_overflow_the_stack() {
    let mut code = Vec::new();
    for _ in 0..10_000 {
        code.extend([abc(TEST, 0, 0, 0), jump(1), abx(SETGLOBAL, 0, 0)]);
    }
    code.push(abc(RETURN, 0, 1, 0));
    assert!(ssa_dump(&Function::new(1, &code).chunk()).is_ok());
}

#[test]
fn damaged_counts_do_not_decide_how_much_to_allocate() {
    let chunk = Function::new(0, &[abc(RETURN, 0, 1, 0)]).chunk();
    // The counts of the code, constants, prototypes, lines, locals and upvalue names.
    let code = 12 + 8 + 4 + 4 + 4;
    let constants = code + 4 + 4;
    let protos = constants + 4 + 1 + 8 + 2;
    for count in [code, constants, protos, protos + 4, protos + 8, protos + 12] {
        let mut damaged = chunk.clone();
        damaged[count..count + 4].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(
            decompile_with_options(&damaged, DecompOptions::core()).is_err(),
            "count at {count}"
        );
    }
}

/// Instructions `luac` never writes, whose effect no source has.
#[test]
fn code_that_fits_no_source_is_an_error() {
    let end = abc(RETURN, 0, 1, 0);
    let list = |batch| {
        [
            abc(NEWTABLE, 1, 1, 0),
            abc(MOVE, 2, 0, 0),
            abc(SETLIST, 1, 1, batch),
            abc(RETURN, 1, 2, 0),
            end,
        ]
    };
    assert!(Function::new(1, &list(1)).decompile().is_ok());

    let cases: [(&str, &[u32]); 10] = [
        ("concat of nothing", &[abc(CONCAT, 1, 9, 0), end]),
        ("concat of one value", &[abc(CONCAT, 1, 0, 0), end]),
        ("list items stored past the first fifty", &list(2)),
        (
            "function that ends by returning a value",
            &[abc(RETURN, 0, 2, 0)],
        ),
        (
            "tail call that is not returned",
            &[
                abc(MOVE, 1, 0, 0),
                abc(TAILCALL, 1, 1, 0),
                abx(SETGLOBAL, 0, 0),
                end,
            ],
        ),
        (
            "test against neither true nor false",
            &[abc(TEST, 0, 0, 2), jump(1), abx(SETGLOBAL, 0, 0), end],
        ),
        (
            "comparison with neither true nor false",
            &[abc(EQ, 2, 0, 0), jump(1), abx(SETGLOBAL, 0, 0), end],
        ),
        (
            "varargs of a function without any",
            &[abc(VARARG, 1, 2, 0), end],
        ),
        ("register past the stack", &[abc(MOVE, 200, 0, 0), end]),
        (
            "value of a temporary that is gone",
            &[
                abx(LOADK, 1, 0),
                abc(CALL, 1, 1, 1),
                abx(LOADK, 2, 0),
                abc(EQ, 0, 2, K0),
                jump(1),
                abx(SETGLOBAL, 1, 0),
                abx(SETGLOBAL, 2, 0),
                end,
            ],
        ),
    ];
    let mut accepted = String::new();
    for (name, code) in cases {
        if let Ok(source) = Function::new(1, code).decompile() {
            let _ = writeln!(accepted, "{name}:\n{source}");
        }
    }
    assert_eq!(accepted, "");
}
