use crate::decompile::{
    ast::{BinOp, Block, Expr, Stmt, UnOp},
    lower::negate,
};

use super::engine::{CleanContext, Rewrite, Rule};

pub struct ElseIfChain;

impl Rule for ElseIfChain {
    fn rewrite_stmt(&self, stmt: Stmt, _ctx: &CleanContext) -> Rewrite<Stmt> {
        let Stmt::If {
            mut arms,
            else_: Some(else_block),
        } = stmt
        else {
            return Rewrite::unchanged(stmt);
        };
        let [
            Stmt::If {
                arms: nested_arms,
                else_: nested_else,
            },
        ] = else_block.0.as_slice()
        else {
            return Rewrite::unchanged(Stmt::If {
                arms,
                else_: Some(else_block),
            });
        };
        arms.extend(nested_arms.iter().cloned());
        Rewrite::changed(Stmt::If {
            arms,
            else_: nested_else.clone(),
        })
    }
}

pub struct DropElseAfterExit;

impl Rule for DropElseAfterExit {
    fn rewrite_block(&self, block: Block, ctx: &CleanContext) -> Rewrite<Block> {
        let last = block.0.len().saturating_sub(1);
        let mut out = Vec::with_capacity(block.0.len());
        let mut changed = false;
        for (index, stmt) in block.0.into_iter().enumerate() {
            let can_move = |arms: &[(Expr, Block)], otherwise: &Block| {
                let is_last = index == last;
                // Moved locals must stay out of sight of what follows, which includes
                // the condition of a `repeat`.
                let hides_locals = is_last && ctx.is_function_body() || !declares_locals(otherwise);
                matches!(arms, [(_, body)] if block_always_exits(body))
                    && (is_last || !block_always_exits(otherwise))
                    && hides_locals
            };
            match stmt {
                Stmt::If {
                    arms,
                    else_: Some(otherwise),
                } if can_move(&arms, &otherwise) => {
                    out.push(Stmt::If { arms, else_: None });
                    out.extend(otherwise.0);
                    changed = true;
                }
                stmt => out.push(stmt),
            }
        }
        if changed {
            Rewrite::changed(Block::new(out))
        } else {
            Rewrite::unchanged(Block::new(out))
        }
    }
}

pub struct EarlyReturnGuard;

impl Rule for EarlyReturnGuard {
    fn rewrite_block(&self, block: Block, ctx: &CleanContext) -> Rewrite<Block> {
        if !ctx.is_function_body() {
            return Rewrite::unchanged(block);
        }
        let [Stmt::If { arms, else_: None }] = block.0.as_slice() else {
            return Rewrite::unchanged(block);
        };
        let [(cond, body)] = arms.as_slice() else {
            return Rewrite::unchanged(block);
        };
        if body.0.is_empty() {
            return Rewrite::unchanged(block);
        }

        let mut stmts = Vec::with_capacity(body.0.len() + 1);
        stmts.push(Stmt::If {
            arms: vec![(
                negate(cond.clone()),
                Block::new(vec![Stmt::Return(Vec::new())]),
            )],
            else_: None,
        });
        stmts.extend(body.0.clone());
        Rewrite::changed(Block::new(stmts))
    }
}

pub struct EmptyBranchCleanup;

impl Rule for EmptyBranchCleanup {
    fn rewrite_block(&self, block: Block, _ctx: &CleanContext) -> Rewrite<Block> {
        let mut out = Vec::with_capacity(block.0.len());
        let mut changed = false;
        for stmt in block.0 {
            if let Stmt::If { arms, else_ } = stmt {
                let original_arm_count = arms.len();
                let else_ = else_.filter(|body| !body.0.is_empty());
                // An empty arm still gates the arms after it and the else block, so
                // only the ones with nothing after them can go, and only if their
                // conditions do nothing.
                let keep = if else_.is_some() {
                    arms.len()
                } else {
                    arms.iter()
                        .rposition(|(cond, body)| !body.0.is_empty() || !is_inert(cond))
                        .map_or(0, |last| last + 1)
                };
                let arms = arms.into_iter().take(keep).collect::<Vec<_>>();
                if arms.is_empty() {
                    changed = true;
                    continue;
                }
                changed |= arms.len() != original_arm_count;
                out.push(Stmt::If { arms, else_ });
                continue;
            }
            out.push(stmt);
        }
        if changed {
            Rewrite::changed(Block::new(out))
        } else {
            Rewrite::unchanged(Block::new(out))
        }
    }

    fn rewrite_stmt(&self, stmt: Stmt, _ctx: &CleanContext) -> Rewrite<Stmt> {
        let Stmt::If {
            arms,
            else_: Some(else_block),
        } = stmt
        else {
            return Rewrite::unchanged(stmt);
        };
        if else_block.0.is_empty() {
            return Rewrite::changed(Stmt::If { arms, else_: None });
        }
        let [(cond, then_block)] = arms.as_slice() else {
            return Rewrite::unchanged(Stmt::If {
                arms,
                else_: Some(else_block),
            });
        };
        if then_block.0.is_empty() {
            return Rewrite::changed(Stmt::If {
                arms: vec![(negate(cond.clone()), else_block)],
                else_: None,
            });
        }
        Rewrite::unchanged(Stmt::If {
            arms,
            else_: Some(else_block),
        })
    }
}

pub struct RedundantDo;

impl Rule for RedundantDo {
    fn rewrite_block(&self, block: Block, _ctx: &CleanContext) -> Rewrite<Block> {
        let mut out = Vec::with_capacity(block.0.len());
        let mut changed = false;
        let last = block.0.len().saturating_sub(1);
        for (index, stmt) in block.0.into_iter().enumerate() {
            let Stmt::Do(body) = stmt else {
                out.push(stmt);
                continue;
            };
            if block_has_local_decls(&body) || (block_always_exits(&body) && index != last) {
                out.push(Stmt::Do(body));
                continue;
            }
            out.extend(body.0);
            changed = true;
        }
        if changed {
            Rewrite::changed(Block::new(out))
        } else {
            Rewrite::unchanged(Block::new(out))
        }
    }
}

/// Return whether evaluating `expr` cannot call anything or fail.
fn is_inert(expr: &Expr) -> bool {
    match expr {
        Expr::Nil
        | Expr::True
        | Expr::False
        | Expr::Number(_)
        | Expr::Integer(_)
        | Expr::Str(_)
        | Expr::Name(_)
        | Expr::Function(_) => true,
        Expr::Paren(inner)
        | Expr::Unary {
            op: UnOp::Not,
            operand: inner,
        } => is_inert(inner),
        Expr::Binary {
            op: BinOp::And | BinOp::Or,
            lhs,
            rhs,
        } => is_inert(lhs) && is_inert(rhs),
        _ => false,
    }
}

fn block_always_exits(block: &Block) -> bool {
    let Some(last) = block.0.last() else {
        return false;
    };
    match last {
        Stmt::Return(_) | Stmt::Break => true,
        Stmt::Do(body) => block_always_exits(body),
        Stmt::If { arms, else_ } => {
            !arms.is_empty()
                && arms.iter().all(|(_, body)| block_always_exits(body))
                && else_.as_ref().is_some_and(block_always_exits)
        }
        _ => false,
    }
}

/// Return whether `block` itself declares a local, outside any nested block.
fn declares_locals(block: &Block) -> bool {
    block.0.iter().any(|stmt| {
        matches!(
            stmt,
            Stmt::Local { .. } | Stmt::Function { local: true, .. }
        )
    })
}

fn block_has_local_decls(block: &Block) -> bool {
    block.0.iter().any(stmt_has_local_decls)
}

fn stmt_has_local_decls(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Local { .. } | Stmt::Function { local: true, .. } => true,
        Stmt::Do(body)
        | Stmt::While { body, .. }
        | Stmt::Repeat { body, .. }
        | Stmt::NumericFor { body, .. }
        | Stmt::GenericFor { body, .. } => block_has_local_decls(body),
        Stmt::If { arms, else_ } => {
            arms.iter().any(|(_, body)| block_has_local_decls(body))
                || else_.as_ref().is_some_and(block_has_local_decls)
        }
        Stmt::Function { .. } | Stmt::FunctionDecl { .. } => false,
        _ => false,
    }
}
