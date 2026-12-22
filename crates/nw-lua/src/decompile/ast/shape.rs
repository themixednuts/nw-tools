//! A walk that finds how deep a tree is and which function bodies it still lacks.
//!
//! It does not recurse, so it is safe on a tree too deep for anything else.

use super::{Block, Expr, FuncBody, Stmt, TableField};

/// A node of the tree.
enum Node<'a> {
    Block(&'a mut Block),
    Stmt(&'a mut Stmt),
    Expr(&'a mut Expr),
    Body(&'a mut FuncBody),
}

/// Return how deep `block` is, and the bodies in it that are to be filled in, each with
/// its own depth.
pub(crate) fn block_shape(block: &mut Block) -> (usize, Vec<(&mut FuncBody, usize)>) {
    shape(Node::Block(block))
}

/// Return how deep `expr` is.
pub(crate) fn expr_depth(expr: &mut Expr) -> usize {
    shape(Node::Expr(expr)).0
}

fn shape(root: Node<'_>) -> (usize, Vec<(&mut FuncBody, usize)>) {
    let mut deepest = 0;
    let mut missing = Vec::new();
    let mut pending = vec![(root, 1)];
    while let Some((node, depth)) = pending.pop() {
        deepest = deepest.max(depth);
        let mut push = |child| pending.push((child, depth + 1));
        match node {
            Node::Body(body) if body.closure.is_some() => missing.push((body, depth)),
            Node::Body(body) => push(Node::Block(&mut body.body)),
            Node::Block(block) => block.0.iter_mut().for_each(|stmt| push(Node::Stmt(stmt))),
            Node::Stmt(stmt) => stmt_children(stmt, push),
            Node::Expr(expr) => expr_children(expr, push),
        }
    }
    (deepest, missing)
}

fn stmt_children<'a>(stmt: &'a mut Stmt, mut push: impl FnMut(Node<'a>)) {
    match stmt {
        Stmt::Local { values, .. } | Stmt::Return(values) => {
            values.iter_mut().for_each(|value| push(Node::Expr(value)));
        }
        Stmt::Assign { targets, values } => {
            targets
                .iter_mut()
                .chain(values)
                .for_each(|value| push(Node::Expr(value)));
        }
        Stmt::Call(call) => push(Node::Expr(call)),
        Stmt::Do(body) => push(Node::Block(body)),
        Stmt::While { cond, body } | Stmt::Repeat { body, cond } => {
            push(Node::Expr(cond));
            push(Node::Block(body));
        }
        Stmt::If { arms, else_ } => {
            for (cond, body) in arms {
                push(Node::Expr(cond));
                push(Node::Block(body));
            }
            else_.iter_mut().for_each(|body| push(Node::Block(body)));
        }
        Stmt::NumericFor {
            start,
            stop,
            step,
            body,
            ..
        } => {
            push(Node::Expr(start));
            push(Node::Expr(stop));
            step.iter_mut().for_each(|step| push(Node::Expr(step)));
            push(Node::Block(body));
        }
        Stmt::GenericFor { exprs, body, .. } => {
            exprs.iter_mut().for_each(|value| push(Node::Expr(value)));
            push(Node::Block(body));
        }
        Stmt::Function { body, .. } | Stmt::FunctionDecl { body, .. } => push(Node::Body(body)),
        Stmt::Break | Stmt::Goto(_) | Stmt::Label(_) => {}
    }
}

fn expr_children<'a>(expr: &'a mut Expr, mut push: impl FnMut(Node<'a>)) {
    match expr {
        Expr::Index { obj, key } => {
            push(Node::Expr(obj));
            push(Node::Expr(key));
        }
        Expr::Field { obj, .. } => push(Node::Expr(obj)),
        Expr::Call { func, args, .. } => {
            push(Node::Expr(func));
            args.iter_mut().for_each(|value| push(Node::Expr(value)));
        }
        Expr::Function(body) => push(Node::Body(body)),
        Expr::Table(fields) => {
            for field in fields {
                match field {
                    TableField::List(value) | TableField::Named { value, .. } => {
                        push(Node::Expr(value));
                    }
                    TableField::ExprKey { key, value } => {
                        push(Node::Expr(key));
                        push(Node::Expr(value));
                    }
                }
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            push(Node::Expr(lhs));
            push(Node::Expr(rhs));
        }
        Expr::Unary { operand, .. } | Expr::Paren(operand) => push(Node::Expr(operand)),
        Expr::Nil
        | Expr::True
        | Expr::False
        | Expr::VarArg
        | Expr::Number(_)
        | Expr::Integer(_)
        | Expr::Str(_)
        | Expr::Name(_)
        | Expr::Global(_) => {}
    }
}
