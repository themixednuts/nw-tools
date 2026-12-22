# Undo `luac`'s code generation

Status: resolved

## Question

How can the decompiler stop failing on game scripts, and stop returning source
that behaves differently from the bytecode?

## Finding

Reconstruction from SSA lost what the bytecode says about its source. SSA keeps
neither which registers were locals nor the order in which temporaries were
filled, so later passes guessed both. Of the game's 1,394 scripts, 21 failed and
818 held a function that behaved differently after recompiling.

## Decision

`luac` is a single-pass compiler with few, regular shapes, so
`decompile::lower` inverts it directly. [ARCHITECTURE.md](../../../ARCHITECTURE.md#5-how-lowering-works)
describes the method. The old analysis, boolean, control-flow, expression,
statement, multi-value, reconstruction and naming modules are gone.

Choices that proved wrong on the way:

- Treating a local that nothing reads as a temporary broke 17 scripts. An
  ambiguous write now gets the usual reading, and is read the other way only
  after a failure that names it.
- Sugar for `local f = function` in the idiomatic pass captured an outer variable
  spelled the same. Lowering sees the register captures, so it decides.
- Moving an `else` body behind its `if` widened the scope of the body's locals.

## Evidence

[DECOMPILE_FIDELITY.md](../../DECOMPILE_FIDELITY.md#bytecode-equivalence) has the
measurements. `tests/round_trip.rs` holds one fixture per shape that was misread.
