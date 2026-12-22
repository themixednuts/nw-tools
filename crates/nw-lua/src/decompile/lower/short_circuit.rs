//! Rebuilds `and`, `or` and `not` from chains of conditional jumps.
//!
//! `luac` compiles a short-circuit expression to its operands in source order, each
//! followed by one conditional jump. A jump goes to the start of a later operand or
//! out of the expression. [`reduce`] merges neighbouring operands until one is left,
//! which undoes that for any nesting.

use crate::decompile::ast::{BinOp, Expr, UnOp};

/// Where an operand's jump goes when it is taken. Otherwise control falls through to
/// the next operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Exit {
    /// The expression's value is this operand, taken when it is truthy.
    True,
    /// The expression's value is this operand, taken when it is falsy.
    False,
    /// Another pc, taken when the operand's truth is `when`.
    Jump { target: usize, when: bool },
}

impl Exit {
    const fn taken_when(self) -> bool {
        match self {
            Self::True => true,
            Self::False => false,
            Self::Jump { when, .. } => when,
        }
    }

    const fn target(self) -> Option<usize> {
        match self {
            Self::Jump { target, .. } => Some(target),
            Self::True | Self::False => None,
        }
    }
}

/// One operand and its jump.
#[derive(Debug, Clone)]
pub(super) struct Operand {
    /// First pc of the code that evaluates the operand.
    pub(super) start: usize,
    pub(super) value: Expr,
    pub(super) exit: Exit,
}

/// Merge operands until no pair can be merged.
///
/// `after` is the pc control falls through to after the last operand. `same` compares
/// two pcs as destinations.
pub(super) fn reduce(
    mut operands: Vec<Operand>,
    after: usize,
    same: impl Fn(usize, usize) -> bool,
) -> Vec<Operand> {
    while let Some((index, merged)) = merge_step(&operands, after, &same) {
        operands[index] = merged;
        operands.remove(index + 1);
    }
    operands
}

fn merge_step(
    operands: &[Operand],
    after: usize,
    same: &impl Fn(usize, usize) -> bool,
) -> Option<(usize, Operand)> {
    let is_entered = |index: usize| {
        operands
            .iter()
            .filter_map(|operand| operand.exit.target())
            .any(|target| target == operands[index].start)
    };
    let pairs = || {
        operands
            .windows(2)
            .enumerate()
            .filter(|(index, _)| !is_entered(index + 1))
    };

    // `x` skips `y`: the pair is `x and y` or `x or y` with `y`'s exit.
    for (index, pair) in pairs() {
        let [x, y] = pair else { continue };
        let Exit::Jump { target, when } = x.exit else {
            continue;
        };
        let skips = operands
            .get(index + 2)
            .map_or_else(|| same(target, after), |next| next.start == target);
        if !skips || y.exit.target() == Some(target) {
            continue;
        }
        let value = if y.exit.taken_when() {
            and(truth(x.value.clone(), !when), y.value.clone())
        } else {
            or(truth(x.value.clone(), when), y.value.clone())
        };
        return Some((index, merged(x, value, y.exit)));
    }

    // Both leave to the same place.
    for (index, pair) in pairs() {
        let [x, y] = pair else { continue };
        let (value, exit) = match (x.exit, y.exit) {
            (Exit::True, Exit::True) => (or(x.value.clone(), y.value.clone()), Exit::True),
            (Exit::False, Exit::False) => (and(x.value.clone(), y.value.clone()), Exit::False),
            (
                Exit::Jump { target, when },
                Exit::Jump {
                    target: other,
                    when: other_when,
                },
            ) if same(target, other) => {
                if when && other_when {
                    (or(x.value.clone(), y.value.clone()), x.exit)
                } else {
                    let falls = |operand: &Operand, when: bool| truth(operand.value.clone(), !when);
                    (
                        and(falls(x, when), falls(y, other_when)),
                        Exit::Jump {
                            target,
                            when: false,
                        },
                    )
                }
            }
            _ => continue,
        };
        return Some((index, merged(x, value, exit)));
    }
    None
}

fn merged(first: &Operand, value: Expr, exit: Exit) -> Operand {
    Operand {
        start: first.start,
        value,
        exit,
    }
}

/// Combine reduced operands with the value the expression ends on.
///
/// Without a `last` value, falling through the last operand yields `false`. That
/// operand is a [`boolean`], so its own value is the result. Returns `None` when an operand still jumps
/// inside the expression.
pub(super) fn select(mut operands: Vec<Operand>, last: Option<Expr>) -> Option<Expr> {
    let last = match last {
        Some(last) => last,
        None => operands
            .pop()
            .filter(|operand| operand.exit == Exit::True)
            .map(|operand| operand.value)?,
    };
    operands
        .into_iter()
        .rev()
        .try_fold(last, |rest, operand| match operand.exit {
            Exit::True => Some(or(operand.value, rest)),
            Exit::False => Some(and(operand.value, rest)),
            Exit::Jump { .. } => None,
        })
}

/// `value` when `positive`, its negation otherwise. Only the truth of the result is
/// meaningful.
pub(super) fn truth(value: Expr, positive: bool) -> Expr {
    if positive { value } else { negate(value) }
}

/// Negate a condition without changing what it evaluates or in which order.
///
/// `<` and `<=` keep an explicit `not`: `not (a < b)` and `a >= b` differ when either
/// side is NaN or has comparison metamethods.
pub(crate) fn negate(value: Expr) -> Expr {
    match value {
        Expr::True => Expr::False,
        Expr::False | Expr::Nil => Expr::True,
        Expr::Unary {
            op: UnOp::Not,
            operand,
        } => *operand,
        Expr::Binary { op, lhs, rhs } => {
            let flipped = match op {
                BinOp::And => BinOp::Or,
                BinOp::Or => BinOp::And,
                BinOp::Eq => BinOp::Ne,
                BinOp::Ne => BinOp::Eq,
                _ => return not(Expr::Binary { op, lhs, rhs }),
            };
            if matches!(op, BinOp::And | BinOp::Or) {
                return Expr::Binary {
                    op: flipped,
                    lhs: Box::new(negate(*lhs)),
                    rhs: Box::new(negate(*rhs)),
                };
            }
            Expr::Binary {
                op: flipped,
                lhs,
                rhs,
            }
        }
        value => not(value),
    }
}

/// Make a condition evaluate to `true` or `false` rather than to an operand.
pub(super) fn boolean(value: Expr) -> Expr {
    if is_boolean(&value) {
        value
    } else {
        not(not(value))
    }
}

fn is_boolean(value: &Expr) -> bool {
    match value {
        Expr::True | Expr::False | Expr::Unary { op: UnOp::Not, .. } => true,
        Expr::Binary { op, lhs, rhs } => match op {
            BinOp::And | BinOp::Or => is_boolean(lhs) && is_boolean(rhs),
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => true,
            _ => false,
        },
        _ => false,
    }
}

fn not(value: Expr) -> Expr {
    Expr::Unary {
        op: UnOp::Not,
        operand: Box::new(value),
    }
}

fn and(lhs: Expr, rhs: Expr) -> Expr {
    chain(BinOp::And, lhs, rhs)
}

fn or(lhs: Expr, rhs: Expr) -> Expr {
    chain(BinOp::Or, lhs, rhs)
}

/// Join two operands left-associatively, as Lua parses `a or b or c`.
fn chain(op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
    match rhs {
        Expr::Binary {
            op: inner,
            lhs: middle,
            rhs,
        } if inner == op => Expr::Binary {
            op,
            lhs: Box::new(chain(op, lhs, *middle)),
            rhs,
        },
        rhs => Expr::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn global(name: &str) -> Expr {
        Expr::Global(name.into())
    }

    fn operand(start: usize, name: &str, exit: Exit) -> Operand {
        Operand {
            start,
            value: global(name),
            exit,
        }
    }

    fn jump(target: usize, when: bool) -> Exit {
        Exit::Jump { target, when }
    }

    #[test]
    fn select_nested_in_an_arm_of_another_select() {
        // a and (b or c) or d
        let operands = vec![
            operand(0, "a", jump(30, false)),
            operand(10, "b", Exit::True),
            operand(20, "c", Exit::True),
        ];
        let reduced = reduce(operands, 30, |left, right| left == right);
        assert_eq!(
            select(reduced, Some(global("d"))),
            Some(or(
                and(global("a"), or(global("b"), global("c"))),
                global("d")
            ))
        );
    }

    #[test]
    fn condition_mixing_both_polarities() {
        // if (a or b) and not c then
        let operands = vec![
            operand(0, "a", jump(20, true)),
            operand(10, "b", jump(99, false)),
            operand(20, "c", jump(99, true)),
        ];
        let reduced = reduce(operands, 30, |left, right| left == right);
        assert_eq!(reduced.len(), 1);
        assert_eq!(reduced[0].exit, jump(99, false));
        assert_eq!(
            reduced[0].value,
            and(or(global("a"), global("b")), not(global("c")))
        );
    }

    #[test]
    fn unrelated_exits_do_not_merge() {
        let operands = vec![
            operand(0, "a", jump(50, false)),
            operand(10, "b", jump(60, false)),
        ];
        assert_eq!(reduce(operands, 20, |left, right| left == right).len(), 2);
    }

    #[test]
    fn negating_an_ordering_keeps_the_comparison() {
        let less = Expr::Binary {
            op: BinOp::Lt,
            lhs: Box::new(global("a")),
            rhs: Box::new(global("b")),
        };
        assert_eq!(negate(less.clone()), not(less));
    }
}
