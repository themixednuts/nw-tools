# nw-lua — Lua bytecode disassembler & decompiler

A version-aware Lua bytecode (`.luac`) disassembler and decompiler. The chunk
reader, opcode tables, disassembler and SSA dump derive from
[`Coldzer0/LuaDecompiler`](https://github.com/Coldzer0/LuaDecompiler) at commit
`e75c48a73008187e88cc5a50a2dd06b884247923`; the decompiler itself undoes what Lua 5.1's own
compiler does (§5). The Free Pascal reference is AGPL-3.0; see the
licensing note below.

**Complete target: Lua 5.1** (New World / Lumberyard-O3DE ScriptContext ships PUC-Rio
Lua 5.1 `lundump` bytecode). `LuaVersion` recognizes 5.1–5.5 only at the input
boundary. `LuaTarget` admits a release to chunk decoding, SSA, and decompilation
only after that entire pipeline is implemented; today it contains only 5.1.

> **Licensing:** The upstream reference is AGPL-3.0. The repository owner has chosen to
> keep `nw-lua` under the workspace's MIT license anyway. Do **not** add AGPL headers.
> This is a deliberate decision by the owner.

---

## 1. Design principles (how this port differs from the reference)

The reference is a faithful, working decompiler but it is **string-oriented**: expressions
are cached as `AnsiString` (`TExprMap = array of AnsiString`) and statements are produced
by `EmitLine('local ' + LHS + ' = ' + Expr)`. There is no structured output.

This port keeps the reference's chunk format, opcode semantics and SSA construction. It
replaces the reference's reconstruction heuristics and its string building with a
**compiler pipeline**:

```
bytes
  │  chunk::parse            version-aware lundump reader            [LuaChunk.pas]
  ▼
Chunk { header, root: Proto (tree of nested Protos) }
  │  bytecode::decode        raw u32 → Instruction via OpcodeTable   [LuaOpcodes.pas + LuaDis.pas]
  ▼
Instruction ──► disasm::disassemble   textual disassembly (--mode dis)  [LuaDis.pas]
  │        └──► ir::lift + ir::ssa    SSA dump (--mode ssa)             [LuaSSA.pas / LuaSSAPasses.pas]
  │  decompile::lower        replay over a register stack → **Lua AST** (NOT strings)
  ▼
ast::Block  (structured Stmt/Expr tree)
  │  decompile::idiomatic    AST → AST cleanup (skipped by --no-idiomatic)
  ▼
ast::Block
  │  emit                    AST → full_moon → StyLua → reparse gate
  ▼
String  (--mode dec)
```

**Core rules**

1. **AST, not string pushing.** Decompilation builds a structured tree and materializes it
   into a `full_moon::ast::Block` (the spec-compliant Lua 5.1–5.4 AST) via a thin `emit`
   builder adapter — never by string concatenation. The completed AST is passed directly to
   `stylua` after token positions are materialized, avoiding a redundant stringify/reparse
   boundary. Every formatted result is still re-parsed by `full_moon` as a validity gate. Decision + evidence:
   `docs/AST_DECISION.md`. Structure comes from `decompile::lower`; the `full_moon` tree is
   only the final materialization target, built once, fully-formed.
2. **Use crates instead of hand-rolling classic algorithms** — see §4.
3. **Idiomatic Rust**: owned trees (`Vec<Proto>` not raw pointers), `enum` with data for
   sum types (SSA ops, AST nodes), `Result<_, LuaError>` (thiserror) not sentinels,
   iterators, `&[u8]`/`bstr` for Lua's byte-strings (Lua strings are **not** UTF-8).
4. **Complete targets, not partial versions.** Input detection produces a
   `LuaVersion`; the single boundary conversion to `LuaTarget` rejects releases
   without a complete parse-to-source pipeline. Everything afterward routes
   through `LuaTarget` + `OpcodeTable`. Do not hardcode instruction field widths;
   read them from the active table.
5. **Clippy-clean** under the workspace lints (correctness/suspicious = deny).
6. **Small, single-responsibility files — no monoliths.** Strive for small, focused files
   (a few hundred lines); **hard cap ~1000 lines** — split before you hit it, don't sit at it.
   When a unit outgrows a clean single responsibility, split it into a directory module of
   focused submodules.
7. **Compiler architecture, not a god-object.** The pipeline is discrete passes with explicit,
   typed inputs/outputs (`bytes → Chunk → [Instruction] → ast::Block →
   full_moon::Block → String`). Do **not** port the reference's ~2000-line `TDecompiler` god
   class: each pass is its own module with a narrow API; prefer free functions + small focused
   pass structs over one mega-struct threaded with mutable state. Data flows one direction —
   later passes don't reach back and mutate earlier ones.
8. **One source of truth; compute once; earn every pass.** Encode each rule / semantic / policy
   exactly once and have all consumers query it. Op properties (is-branch / terminator / call,
   defines-dest, RK operand slots, field widths, version quirks) live in ONE op-info /
   `OpcodeTable` layer read by disasm, lowering, and SSA — never scatter `op == JMP || op ==
   FORLOOP …` matches across modules, never sprinkle `if version == V51` checks. Analyses (CFG
   edges, dominators, dominance frontiers, use-counts, def-sites, liveness) are computed **once**
   into typed, indexed results that later passes look up in O(1) — not re-derived by re-walking
   the IR. Extra passes are welcome when each is a *distinct transformation*; they are a **smell**
   when they exist to recompute a fact that should have been stored, or to patch emitted text
   after the fact. Prefer a **fast, few-pass** design: fix the facts at the source, do
   not band-aid downstream. (Multi-pass by design = good; multi-pass to paper over weak data
   modeling = reject.)

---

## 2. Crate layout

```
crates/nw-lua/
  Cargo.toml
  ARCHITECTURE.md            ← this file (design and rules)
  src/
    lib.rs                   public API: parse / disassemble / decompile / build_ssa
    error.rs                 LuaError (thiserror)
    big_stack.rs             runs the recursive passes with room for deep code
    version.rs               recognized LuaVersion + complete LuaTarget capability
    chunk/                   [LuaChunk.pas]
      mod.rs                 Chunk, Proto, Constant, LocVar, UpvalDesc, Header
      reader.rs              ByteReader: endian, sizes, varints, per-version string formats
      header.rs              parse_header (per version)
      proto.rs              parse_proto (per version), code/constants/upvals/debug
    bytecode/                [LuaOpcodes.pas + instruction decode from LuaDis.pas]
      mod.rs
      semantic.rs            SemanticOp enum (~90, version-independent) + names + parse
      table.rs               OpcodeTable (field widths + raw→SemanticOp map),
                             exhaustive target selection + custom-table loader
      instruction.rs         Instruction (decoded A/B/C/Bx/sBx/Ax/sJ/k, RK helpers)
    disasm/
      mod.rs                 disassemble(proto/chunk) -> String   [LuaDis.pas]
    ir/                      [LuaSSA.pas / LuaSSAPasses.pas]
      mod.rs                 SsaFunction, BasicBlock, SsaNode, SsaRef, SsaOp, BinOp/UnOp/RelOp
      cfg.rs                 leader detection, basic-block split, succ/pred edges
      dom.rs                 dominators (petgraph simple_fast) + dominance frontiers
      ssa.rs                 φ placement (Cytron) + rename
      lift.rs                Instruction (SemanticOp) → SsaNode lifting
      operands.rs            authoritative use/def roles, effect facts, loop-control operands
      table.rs               typed NEWTABLE floating-byte allocation/source-count hints
      passes.rs              typed pass pipeline, schedules, reports, analysis cache
      passes/simplify.rs     conservative SSA cleanup transforms [LuaSSAPasses.pas]
      dump.rs                DumpSSA equivalent (--mode ssa)
    decompile/               bytecode → decompiler IR (never strings)
      mod.rs                 driver, DecompOptions
      identifier.rs          which names Lua accepts
      ast/                   compact decompiler IR (the working tree passes build + rewrite)
        mod.rs               re-exports; Block, Name, BinOp, UnOp, TableField, FuncBody
        bindings.rs          one identity-aware usage/collision/rename traversal
        shape.rs             how deep a tree is and which function bodies it still lacks
        stmt.rs              Stmt
        expr.rs              Expr
      lower/                 bytecode → ast::Block, one function at a time (§5)
        mod.rs               entry points, retry loop
        code.rs              decoded instructions, resolved jumps, disabled code
        flow.rs              which reads each register value reaches
        regions.rs           code ranges of `and`/`or`/comparison values
        stack.rs             registers as locals or pending temporaries
        instructions.rs      expressions, calls, constructors, stores
        control.rs           blocks, `if`, `break`, conditions
        loops.rs             `while`, `repeat`, `for`
        values.rs            `and`/`or`/comparisons whose value is kept
        short_circuit.rs     conditions with jumps → `and`/`or`/`not`
        names.rs             parameter, local and upvalue names
        hints.rs             what a failed attempt showed, for the next one
      idiomatic/             semantics-preserving AST cleanup
        engine.rs            generic bottom-up rewriter, fixpoint driver
        structure.rs, sugar.rs, naming_style.rs   rules
    emit/                    the ONLY module that produces Lua text / touches full_moon
      mod.rs                 public: to_source(&decompile::ast::Block) -> Result<String>
      builder.rs             full_moon node builders (token trivia/spacing owned here)
      lower.rs               decompile::ast → full_moon::ast::Block (precedence/parens),
                             then stylua_lib::format_code + full_moon reparse gate
    bin/
      nw-lua.rs              CLI: --mode dis|dec|ssa --annotate --lua-version --opcode-table
  tests/                     integration tests + fixtures
```

The bracketed names are the Coldzer0 files a module derives from. `decompile/` has none:
its reference is `lparser.c` and `lcode.c` from Lua 5.1.5.

---

## 3. Key type sketches (refine against the reference; these fix the boundaries)

Byte-strings: Lua constants/names are raw bytes. Use `bstr::BString` for owned,
`&bstr::BStr` for borrowed. Never assume UTF-8.

```rust
// version.rs
pub enum LuaVersion { V51, V52, V53, V54, V55 }
pub enum LuaTarget { V51 }

// chunk/mod.rs
pub enum Constant { Nil, Boolean(bool), Number(f64), Integer(i64), Str(BString) }
pub struct LocVar   { pub name: BString, pub start_pc: i32, pub end_pc: i32 }
pub struct UpvalDesc{ pub in_stack: bool, pub idx: u8, pub kind: u8, pub name: BString }
pub struct Proto {
    pub source: BString,
    pub line_defined: i32, pub last_line_defined: i32,
    pub code: Vec<u32>,                 // raw instruction words
    pub line_info: Vec<i32>,
    pub constants: Vec<Constant>,
    pub upvalues: Vec<UpvalDesc>,
    pub protos: Vec<Proto>,            // owned nested functions (no raw pointers)
    pub loc_vars: Vec<LocVar>,
    pub max_stack: u8, pub num_params: u8, pub is_vararg: u8,
    pub version: LuaTarget,
}

// bytecode/semantic.rs  — one variant per abstract op across all versions
pub enum SemanticOp { Move, LoadK, LoadBool, LoadNil, GetUpval, GetGlobal, GetTable,
    /* … ~90 … */ Return, ForPrep, ForLoop, TForLoop, SetList, Close, Closure, VarArg,
    Unknown /* raw ordinal with no mapping */ }

// bytecode/table.rs
pub struct OpcodeTable {
    pub version: LuaTarget,
    pub op_bits: u8, pub a_bits: u8, pub b_bits: u8, pub c_bits: u8,
    // + Bx/sBx/Ax/sJ/K derivation; RK bit position
    pub map: Vec<SemanticOp>,          // raw opcode ordinal → SemanticOp
}
impl OpcodeTable {
    pub fn decode(&self, raw: u32) -> Instruction { /* … */ }
}

// ir/mod.rs
pub enum SsaRef { None, Reg { reg: u16, ver: u32 }, Const(u32) }
pub enum BinOp { Add, Sub, Mul, Div, Mod, Pow, IDiv, BAnd, BOr, BXor, Shl, Shr }
pub enum UnOp  { Neg, Not, Len, BNot }
pub enum RelOp { Eq, Lt, Le, Test, TestSet }
// SSA node: common fields + an op enum carrying variant data (idiomatic; replaces the
// reference's flat TSSANode record with kind tag). Multi-register instructions own their
// versioned secondary definitions; no function-global implicit-def side table or pseudo nodes.
pub struct SsaNode { pub pc: i32, pub line: i32, pub dest: SsaRef, pub op: SsaOp, … }
pub enum SsaOp { Nop, Phi { operands: Vec<SsaRef>, blocks: Vec<usize> }, Move(SsaRef),
    LoadK(u32), NewTable { array_hint: TableSizeHint, hash_hint: TableSizeHint },
    /* … */ Branch { rel: RelOp, a: SsaRef, b: SsaRef, invert: bool,
    t_true: i32, t_false: i32 }, Call { … }, /* … */ }

// Every analysis and transform uses these capabilities rather than matching SsaOp again:
// SsaOp::visit_uses / rewrite_uses (with UseRole), SsaNode::visit_defs,
// SsaOp::effects, and SsaOp::control_flow_role. Numeric/generic loop control windows are
// LoopControl values containing three versioned SsaRefs, not unversioned base arithmetic.

// SSA construction owns a typed PassPipeline. PassChange declares preserved analyses;
// PassContext lazily caches value facts and invalidates them centrally. Each pass runs once
// or to a bounded fixpoint and produces a deterministic report. SSA construction runs no
// simplifying transform: even safe folds can erase provenance needed for source/debug bindings.
// The cleanup pipeline is explicit and opt-in.

// Preserve NEWTABLE's encoded floating-byte operand. It is an exact source
// field count only where Lua 5.1's int2fb mapping is injective; larger values
// are allocation capacities and must not be treated as constructor boundaries.
pub struct TableSizeHint(u16);

// decompile/ast — the decompiler's COMPACT WORKING IR. This is NOT "a second Lua AST":
// full_moon remains the sole spec-compliant AST and the output. This IR is the medium the
// decompile passes build and rewrite (inline by use-count, De Morgan, restructure) before
// `emit` materializes full_moon ONCE. Minimal, decompiler-shaped, grows only as passes need.
pub struct Block(pub Vec<Stmt>);
pub enum Stmt { Local{names,attribs,values}, Assign{targets,values}, Call(Expr), Do(Block),
    While{cond,body}, Repeat{body,cond}, If{arms:Vec<(Expr,Block)>, else_:Option<Block>},
    NumericFor{var,start,stop,step,body}, GenericFor{names,exprs,body},
    Function{name,body,local}, Return(Vec<Expr>), Break }
pub enum Expr { Nil, True, False, VarArg, Number(f64), Integer(i64), Str(BString),
    Name(Name), Global(BString), Index{obj,key}, Field{obj,name},
    Call{func,args,method:Option<Name>}, Function(FuncBody), Table(Vec<TableField>),
    Binary{op,lhs,rhs}, Unary{op,operand}, Paren(Box<Expr>) }

// emit — the decompilation OUTPUT AST is full_moon's spec-compliant tree; emit is the ONLY
// module that touches full_moon:
//   decompile::ast::Block -> full_moon::ast::Block -> to_string()
//                         -> stylua_lib::format_code -> full_moon reparse gate
// `builder` owns token trivia/spacing; `lower` owns precedence/parens (full_moon Display
// invents neither). Reuse the proven patterns from the scratchpad `fullmoon_spike`.
```

---

## 4. Dependencies (prefer workspace deps)

| Purpose                              | Crate            | Notes |
|--------------------------------------|------------------|-------|
| Errors                               | `thiserror`      | already a workspace dep |
| Lua byte-strings                     | `bstr`           | `BString`/`BStr`; Lua strings are bytes |
| Endian byte reading                  | `byteorder`      | header-driven endianness/sizes |
| CFG + dominators                     | `petgraph`       | `algo::dominators::simple_fast` **is** Cooper-Harvey-Kennedy — matches the reference's cited algorithm exactly |
| Ordered maps (naming, dedup)         | `indexmap`       | deterministic iteration |
| **Lua AST + serialization (output)** | `full_moon`      | `=2.2.0`, `default-features=false`, `features=["lua54"]`. The spec-compliant Lua 5.1–5.4 AST; `emit` builds a `full_moon::ast::Block` and also re-parses output as a validity gate. See `docs/AST_DECISION.md`. MPL-2.0 — link only, do not copy source. |
| **Formatting**                       | `stylua`         | `=2.5.2`, `default-features=false`, `features=["lua54"]`. Library crate `stylua_lib::format_code(...)`; normalizes the emitted source so `emit` only needs parseable trivia. |
| Runtime-equivalence validation (dev) | `mlua`/PUC lua   | later: run original vs decompiled and diff output |

Add new crates to `[workspace.dependencies]` in the root `Cargo.toml` and reference them
with `workspace = true`.

---

## 5. How lowering works

`luac` compiles in one pass and never optimizes across statements, so each source construct
leaves one of a few instruction shapes. `decompile::lower` replays a function's instructions
over a stack of registers and undoes those shapes in order:

- **Locals and temporaries.** Active locals fill the bottom of the register stack. Every value
  above them is a temporary, which one later instruction consumes. A value read twice, written
  again, or captured is a local. So is a copy of a local that an operator reads, because `luac`
  reads a local operand in place; writing the original there would see later changes to it. Debug
  info, when a chunk has it, names the locals and their scopes; if it contradicts the code, the
  function is lowered again without it.
- **Values with jumps.** `a and b`, `x or y` and `p < q` kept as a value compile to a run of tests
  that ends at one register write. `regions` finds these runs; `short_circuit` turns the jumps
  back into operators.
- **Statements with jumps.** A test that skips forward opens an `if`, a backward jump closes a
  loop, and a jump to a loop's exit is a `break`. Blocks nest, so lowering recurses on ranges.
- **Code that never runs.** `if false`, and statements after `return`, `break` or an endless
  loop, still compile. They come back as disabled code instead of being dropped.
- **Ambiguous shapes.** A few sequences have more than one reading. Lowering takes the usual one.
  If the function then fits no source, the failure names the choice behind it as a `Hint`, and
  the function is lowered again with that choice reversed. A hint that repeats ends the search.
- **Nested functions.** A `CLOSURE` leaves a gap, filled once the function around it is settled.
  Each function is lowered once per attempt of its own, however deep it sits.

Bytecode that no source compiles to is an error: `code::check` rejects operands `luac` never
writes, and lowering rejects shapes and reads of dead registers it cannot express. The checks do
not cover the register of a `CLOSE` or the size hints of a `NEWTABLE`, so damage there can go
unnoticed. Code nested more than `lower::MAX_DEPTH` levels is an error too.

The idiomatic pass then applies small, orthogonal rewrite rules bottom-up to fixpoint. Each rule
preserves behavior, renames only synthetic names, and is binding-aware.
`docs/IDIOMATIC_STYLE.md` lists the rules and their preconditions.

A later Lua release is one complete target: its chunk format, opcode table, semantics, source
syntax, runtime tests and corpus gate land together before it gets a `LuaTarget` variant.

New World chunks are standard PUC 5.1 `lundump`. The game prefixes some entries with its script
asset header, which `nw-tools` strips. `--opcode-table` covers builds with shuffled opcodes.

---

## 6. Validation

- Unit tests per module (decode, dominators, φ placement, emitter precedence).
- Runtime equivalence: `tests/support` compiles a Lua case with `luac`, decompiles it, and compares
  what the original and the result print. It needs `NW_LUA_EXE` and `NW_LUAC_EXE`.
- Exact output: `tests/round_trip.rs` decompiles `fixtures/round_trip/*.luac` and compares the
  source text. Its fixtures are the shapes that are easy to misread. Add one with every
  lowering fix.
- Limits: `tests/limits.rs` builds damaged and very deep chunks in memory. They must end in source
  or an error, never a panic or a stack overflow.
- `full_moon` re-parse of every `--mode dec` output as a syntactic gate.
