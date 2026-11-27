//! What compiled code runs as: every node becomes a closure specialised for its operator and
//! for operands that are variables or constants, and variables in the first block are read
//! straight from it. A run neither matches on node kinds nor looks variables up. Nodes this
//! does not cover (most builtins, assignments to `spl()`) run through [`Machine::eval`], the
//! tree interpreter, which stays the reference for what every node does.

use std::sync::atomic::{AtomicU64, Ordering};

use super::{Builtin, Machine, Node, Op, VAR_SHIFT, assign_filter, binop, math, truth};

/// Variables in the first block, which [`Ctx::vars`] holds.
pub(super) const NEAR: usize = 1 << VAR_SHIFT;

pub(super) type Run = Box<dyn Fn(&mut Ctx) -> f64 + Send + Sync>;

pub(super) struct Ctx<'a> {
    pub vars: &'a [AtomicU64; NEAR],
    pub m: &'a mut Machine,
}

impl Ctx<'_> {
    #[inline(always)]
    fn var(&self, i: usize) -> f64 {
        f64::from_bits(self.vars[i & (NEAR - 1)].load(Ordering::Relaxed))
    }

    #[inline(always)]
    fn set(&self, i: usize, v: f64) {
        self.vars[i & (NEAR - 1)].store(v.to_bits(), Ordering::Relaxed);
    }
}

trait Leaf: Send + Sync + 'static {
    fn get(&self, c: &mut Ctx) -> f64;
}

struct Var(usize);
struct Num(f64);
struct Expr(Run);

impl Leaf for Var {
    #[inline(always)]
    fn get(&self, c: &mut Ctx) -> f64 {
        c.var(self.0)
    }
}

impl Leaf for Num {
    #[inline(always)]
    fn get(&self, _: &mut Ctx) -> f64 {
        self.0
    }
}

impl Leaf for Expr {
    #[inline(always)]
    fn get(&self, c: &mut Ctx) -> f64 {
        (self.0)(c)
    }
}

enum Operand {
    Var(usize),
    Num(f64),
    Expr(Run),
}

fn operand(n: &Node) -> Operand {
    match n {
        Node::Num(v) => Operand::Num(*v),
        Node::Var(i) if *i < NEAR => Operand::Var(*i),
        n => Operand::Expr(compile(n)),
    }
}

/// Binds `$a` to the operand as its own type, so `$body` is compiled for each kind.
macro_rules! leaf {
    ($o:expr, |$a:ident| $body:expr) => {
        match $o {
            Operand::Var(i) => {
                let $a = Var(i);
                $body
            }
            Operand::Num(v) => {
                let $a = Num(v);
                $body
            }
            Operand::Expr(f) => {
                let $a = Expr(f);
                $body
            }
        }
    };
}

macro_rules! leaves {
    ($x:expr, $y:expr, |$a:ident, $b:ident| $body:expr) => {
        leaf!($x, |$a| leaf!($y, |$b| $body))
    };
}

/// A product of two variables or of a variable and a constant, evaluated inside the sum or
/// difference it is a term of (`b0 * x + b1 * x1`), as filters are written.
struct Prod<A, B>(A, B);

impl<A: Leaf, B: Leaf> Leaf for Prod<A, B> {
    #[inline(always)]
    fn get(&self, c: &mut Ctx) -> f64 {
        let x = self.0.get(c);
        let y = self.1.get(c);
        binop(Op::Mul, x, y)
    }
}

enum Term {
    Leaf(Operand),
    VarVar(usize, usize),
    VarNum(usize, f64),
    NumVar(f64, usize),
}

fn term(n: &Node) -> Term {
    if let Node::Bin(Op::Mul, a, b) = n {
        match (operand_if_simple(a), operand_if_simple(b)) {
            (Some(Operand::Var(i)), Some(Operand::Var(j))) => return Term::VarVar(i, j),
            (Some(Operand::Var(i)), Some(Operand::Num(v))) => return Term::VarNum(i, v),
            (Some(Operand::Num(v)), Some(Operand::Var(j))) => return Term::NumVar(v, j),
            _ => {}
        }
    }
    Term::Leaf(operand(n))
}

fn operand_if_simple(n: &Node) -> Option<Operand> {
    match n {
        Node::Num(v) => Some(Operand::Num(*v)),
        Node::Var(i) if *i < NEAR => Some(Operand::Var(*i)),
        _ => None,
    }
}

macro_rules! term {
    ($t:expr, |$a:ident| $body:expr) => {
        match $t {
            Term::Leaf(o) => leaf!(o, |$a| $body),
            Term::VarVar(i, j) => {
                let $a = Prod(Var(i), Var(j));
                $body
            }
            Term::VarNum(i, v) => {
                let $a = Prod(Var(i), Num(v));
                $body
            }
            Term::NumVar(v, j) => {
                let $a = Prod(Num(v), Var(j));
                $body
            }
        }
    };
}

macro_rules! terms {
    ($x:expr, $y:expr, |$a:ident, $b:ident| $body:expr) => {
        term!($x, |$a| term!($y, |$b| $body))
    };
}

/// Instantiates `$make!(Op::X)` for the operator `$op`.
macro_rules! per_op {
    ($op:expr, $make:ident) => {
        match $op {
            Op::Add => $make!(Op::Add),
            Op::Sub => $make!(Op::Sub),
            Op::Mul => $make!(Op::Mul),
            Op::Div => $make!(Op::Div),
            Op::Mod => $make!(Op::Mod),
            Op::Pow => $make!(Op::Pow),
            Op::Or => $make!(Op::Or),
            Op::And => $make!(Op::And),
            Op::Xor => $make!(Op::Xor),
            Op::Shl => $make!(Op::Shl),
            Op::Shr => $make!(Op::Shr),
            Op::Eq => $make!(Op::Eq),
            Op::ExactEq => $make!(Op::ExactEq),
            Op::Ne => $make!(Op::Ne),
            Op::ExactNe => $make!(Op::ExactNe),
            Op::Lt => $make!(Op::Lt),
            Op::Gt => $make!(Op::Gt),
            Op::Le => $make!(Op::Le),
            Op::Ge => $make!(Op::Ge),
        }
    };
}

/// Runs the tree interpreter on the node, for what has no closure of its own.
fn by_tree(n: &Node) -> Run {
    let n = n.clone();
    Box::new(move |c| c.m.eval(&n))
}

/// Compiles a node to the closure that evaluates it as [`Machine::eval`] does.
pub(super) fn compile(n: &Node) -> Run {
    match n {
        Node::Num(v) => {
            let v = *v;
            Box::new(move |_| v)
        }
        Node::Var(i) if *i < NEAR => {
            let i = *i;
            Box::new(move |c| c.var(i))
        }
        Node::Var(_) => by_tree(n),
        Node::Mem(base, idx) => leaves!(operand(base), operand(idx), |a, b| read(a, b)),
        Node::Assign(target, value, checked) => assign(n, target, value, *checked),
        Node::OpAssign(op, target, value) => match &**target {
            Node::Var(i) if *i < NEAR => leaf!(operand(value), |a| op_var(*op, *i, a)),
            Node::Mem(base, idx) => {
                let value = compile(value);
                leaves!(operand(base), operand(idx), |a, b| op_mem(*op, a, b, value))
            }
            _ => by_tree(n),
        },
        Node::Bin(op @ (Op::Add | Op::Sub), a, b) => terms!(term(a), term(b), |x, y| sum(*op, x, y)),
        Node::Bin(op, a, b) => leaves!(operand(a), operand(b), |x, y| bin(*op, x, y)),
        Node::Neg(a) => leaf!(operand(a), |x| Box::new(move |c| -x.get(c))),
        Node::Not(a) => leaf!(operand(a), |x| Box::new(move |c| (!truth(x.get(c))) as u8 as f64)),
        Node::AndAlso(a, b) => {
            let (a, b) = (compile(a), compile(b));
            Box::new(move |c| (truth(a(c)) && truth(b(c))) as u8 as f64)
        }
        Node::OrElse(a, b) => {
            let (a, b) = (compile(a), compile(b));
            Box::new(move |c| (truth(a(c)) || truth(b(c))) as u8 as f64)
        }
        Node::Cond(cond, yes, no) => {
            let yes = compile(yes);
            let no = no.as_deref().map(compile);
            match &**cond {
                Node::Bin(
                    op @ (Op::Eq | Op::ExactEq | Op::Ne | Op::ExactNe | Op::Lt | Op::Gt | Op::Le | Op::Ge),
                    a,
                    b,
                ) => {
                    leaves!(operand(a), operand(b), |x, y| branch_on(*op, x, y, yes, no))
                }
                cond => leaf!(operand(cond), |x| branch(x, yes, no)),
            }
        }
        Node::Seq(items) => seq(items),
        Node::While(body) => {
            let body = compile(body);
            Box::new(move |c| {
                let mut n = 0;
                while truth(body(c)) && n < 1_000_000 {
                    n += 1;
                }
                0.0
            })
        }
        Node::Loop(count, body) => {
            let (count, body) = (compile(count), compile(body));
            Box::new(move |c| {
                let n = count(c).clamp(0.0, 1_000_000.0) as usize;
                for _ in 0..n {
                    body(c);
                }
                1.0
            })
        }
        Node::Call(b, args) => call(*b, args),
    }
}

fn seq(items: &[Node]) -> Run {
    let mut items: Vec<Run> = items.iter().map(compile).collect();
    match items.len() {
        0 => Box::new(|_| 0.0),
        1 => items.pop().unwrap(),
        2 => {
            let b = items.pop().unwrap();
            let a = items.pop().unwrap();
            Box::new(move |c| {
                a(c);
                b(c)
            })
        }
        _ => {
            let last = items.pop().unwrap();
            let items = items.into_boxed_slice();
            Box::new(move |c| {
                for i in &items {
                    i(c);
                }
                last(c)
            })
        }
    }
}

fn bin<A: Leaf, B: Leaf>(op: Op, a: A, b: B) -> Run {
    macro_rules! make {
        ($op:expr) => {
            Box::new(move |c| {
                let x = a.get(c);
                let y = b.get(c);
                binop($op, x, y)
            })
        };
    }
    per_op!(op, make)
}

fn sum<A: Leaf, B: Leaf>(op: Op, a: A, b: B) -> Run {
    macro_rules! make {
        ($op:expr) => {
            Box::new(move |c| {
                let x = a.get(c);
                let y = b.get(c);
                binop($op, x, y)
            })
        };
    }
    match op {
        Op::Add => make!(Op::Add),
        _ => make!(Op::Sub),
    }
}

fn branch<A: Leaf>(cond: A, yes: Run, no: Option<Run>) -> Run {
    match no {
        Some(no) => Box::new(move |c| if truth(cond.get(c)) { yes(c) } else { no(c) }),
        None => Box::new(move |c| if truth(cond.get(c)) { yes(c) } else { 0.0 }),
    }
}

/// `a < b ? …`, with the comparison in the branch's own closure.
fn branch_on<A: Leaf, B: Leaf>(op: Op, a: A, b: B, yes: Run, no: Option<Run>) -> Run {
    macro_rules! make {
        ($op:expr) => {{
            let test = move |c: &mut Ctx| {
                let x = a.get(c);
                let y = b.get(c);
                truth(binop($op, x, y))
            };
            match no {
                Some(no) => Box::new(move |c| if test(c) { yes(c) } else { no(c) }),
                None => Box::new(move |c| if test(c) { yes(c) } else { 0.0 }),
            }
        }};
    }
    match op {
        Op::Eq => make!(Op::Eq),
        Op::ExactEq => make!(Op::ExactEq),
        Op::Ne => make!(Op::Ne),
        Op::ExactNe => make!(Op::ExactNe),
        Op::Lt => make!(Op::Lt),
        Op::Gt => make!(Op::Gt),
        Op::Le => make!(Op::Le),
        Op::Ge => make!(Op::Ge),
        _ => unreachable!(),
    }
}

fn read<A: Leaf, B: Leaf>(base: A, idx: B) -> Run {
    Box::new(move |c| {
        let at = base.get(c) + idx.get(c);
        c.m.read(at)
    })
}

fn op_var<A: Leaf>(op: Op, i: usize, a: A) -> Run {
    macro_rules! make {
        ($op:expr) => {
            Box::new(move |c| {
                let rhs = a.get(c);
                let r = binop($op, c.var(i), rhs);
                c.set(i, r);
                r
            })
        };
    }
    per_op!(op, make)
}

fn op_mem<A: Leaf, B: Leaf>(op: Op, base: A, idx: B, value: Run) -> Run {
    Box::new(move |c| {
        let rhs = value(c);
        let at = base.get(c) + idx.get(c);
        let r = binop(op, c.m.read(at), rhs);
        c.m.write(at, r);
        r
    })
}

fn assign(n: &Node, target: &Node, value: &Node, checked: bool) -> Run {
    match target {
        Node::Var(i) if *i < NEAR => {
            let i = *i;
            if let Node::Bin(op @ (Op::Add | Op::Sub), a, b) = value {
                return match checked {
                    true => terms!(term(a), term(b), |x, y| set_var_bin::<true, _, _>(*op, i, x, y)),
                    false => terms!(term(a), term(b), |x, y| set_var_bin::<false, _, _>(*op, i, x, y)),
                };
            }
            if let Node::Bin(op @ (Op::Mul | Op::Div), a, b) = value {
                return match checked {
                    true => leaves!(operand(a), operand(b), |x, y| set_var_bin::<true, _, _>(*op, i, x, y)),
                    false => leaves!(operand(a), operand(b), |x, y| set_var_bin::<false, _, _>(*op, i, x, y)),
                };
            }
            match (operand(value), checked) {
                (Operand::Num(v), _) => {
                    let v = if checked { assign_filter(v) } else { v };
                    Box::new(move |c| {
                        c.set(i, v);
                        v
                    })
                }
                (o, true) => leaf!(o, |a| set_var::<true, _>(i, a)),
                (o, false) => leaf!(o, |a| set_var::<false, _>(i, a)),
            }
        }
        Node::Mem(base, idx) => {
            let value = compile(value);
            match checked {
                true => leaves!(operand(base), operand(idx), |a, b| set_mem::<true, _, _>(value, a, b)),
                false => leaves!(operand(base), operand(idx), |a, b| set_mem::<false, _, _>(value, a, b)),
            }
        }
        _ => by_tree(n),
    }
}

fn set_var<const CHECKED: bool, A: Leaf>(i: usize, a: A) -> Run {
    Box::new(move |c| {
        let v = a.get(c);
        let v = if CHECKED { assign_filter(v) } else { v };
        c.set(i, v);
        v
    })
}

/// `x = a op b` for the arithmetic operators, in one closure.
fn set_var_bin<const CHECKED: bool, A: Leaf, B: Leaf>(op: Op, i: usize, a: A, b: B) -> Run {
    macro_rules! make {
        ($op:expr) => {
            Box::new(move |c| {
                let x = a.get(c);
                let y = b.get(c);
                let v = binop($op, x, y);
                let v = if CHECKED { assign_filter(v) } else { v };
                c.set(i, v);
                v
            })
        };
    }
    match op {
        Op::Add => make!(Op::Add),
        Op::Sub => make!(Op::Sub),
        Op::Mul => make!(Op::Mul),
        _ => make!(Op::Div),
    }
}

fn set_mem<const CHECKED: bool, A: Leaf, B: Leaf>(value: Run, base: A, idx: B) -> Run {
    Box::new(move |c| {
        let v = value(c);
        let v = if CHECKED { assign_filter(v) } else { v };
        let at = base.get(c) + idx.get(c);
        c.m.write(at, v);
        v
    })
}

fn call(b: Builtin, args: &[Node]) -> Run {
    use Builtin::*;
    match (b, args) {
        (
            Sin | Cos | Tan | Asin | Acos | Atan | Sqrt | Exp | Log | Log10 | Floor | Ceil | Abs | Sqr | Sign | Invsqrt,
            [x],
        ) => {
            leaf!(operand(x), |a| unary(b, a))
        }
        (Atan2 | Pow | Min | Max | MaxPtr, [x, y]) => leaves!(operand(x), operand(y), |a, c| binary(b, a, c)),
        _ => {
            let args = args.to_vec();
            Box::new(move |c| c.m.builtin(b, &args))
        }
    }
}

fn unary<A: Leaf>(b: Builtin, a: A) -> Run {
    macro_rules! make {
        ($($f:ident),*) => {
            match b {
                $(Builtin::$f => Box::new(move |c| math(Builtin::$f, a.get(c), 0.0)),)*
                _ => unreachable!(),
            }
        };
    }
    make!(Sin, Cos, Tan, Asin, Acos, Atan, Sqrt, Exp, Log, Log10, Floor, Ceil, Abs, Sqr, Sign, Invsqrt)
}

fn binary<A: Leaf, B: Leaf>(b: Builtin, x: A, y: B) -> Run {
    macro_rules! make {
        ($($f:ident),*) => {
            match b {
                $(Builtin::$f => Box::new(move |c| {
                    let u = x.get(c);
                    let v = y.get(c);
                    math(Builtin::$f, u, v)
                }),)*
                _ => unreachable!(),
            }
        };
    }
    make!(Atan2, Pow, Min, Max, MaxPtr)
}
