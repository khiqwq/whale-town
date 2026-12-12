//! Zero-dependency recursive-descent AST assertion parser and extensible `Snapshot` evaluator.
//!
//! Grammar:
//! ```text
//! Assertion    := AdditiveExpr CompOp AdditiveExpr EOF
//! CompOp       := '==' | '!=' | '>=' | '<=' | '>' | '<'
//! AdditiveExpr := UnaryExpr ( ('+' | '-') UnaryExpr )*
//! UnaryExpr    := ('+' | '-') UnaryExpr | PrimaryExpr
//! PrimaryExpr  := Literal | '(' AdditiveExpr ')' | FuncCall | PathExpr
//! FuncCall     := ('delta' | 'before') '(' PathExpr ')'   // allowed in `post` only
//! PathExpr     := Ident ( '.' Ident | '[' (StringLit | IntLit) ']' )*
//! ```

use crate::types::EvalOutcome;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::OnceLock;
use thiserror::Error;

// ============================================================================
// Extensible Namespace Registry
// ============================================================================

/// Built-in root namespaces available in `pre` and `post` assertions.
pub const BUILTIN_NAMESPACES: &[&str] = &[
    "goods", "grid", "gridplot", "inv", "items", "listing", "me", "merchant", "owned", "plots",
    "roads", "seedq", "seeds", "subusers", "wh",
];

/// Data section hint used by `needed_sections` to minimize snapshot HTTP calls.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SnapshotSection {
    MeFull,
    Grids,
    Seeds,
    Plots,
    Listings,
    Merchants,
    Subusers,
    TransfersIn,
    Roads,
    RoadsAll,
    Custom(String),
}

struct NamespaceRegistry {
    /// Maps `namespace_name -> Option<SnapshotSection>`.
    namespaces: RwLock<BTreeMap<String, Option<SnapshotSection>>>,
}

fn global_ns_registry() -> &'static NamespaceRegistry {
    static REG: OnceLock<NamespaceRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut m = BTreeMap::new();
        m.insert("me".to_string(), None);
        m.insert("inv".to_string(), None);
        m.insert("goods".to_string(), None);
        m.insert("wh".to_string(), Some(SnapshotSection::Grids));
        m.insert("grid".to_string(), Some(SnapshotSection::Grids));
        m.insert("owned".to_string(), Some(SnapshotSection::Grids));
        m.insert("seeds".to_string(), Some(SnapshotSection::Seeds));
        m.insert("seedq".to_string(), Some(SnapshotSection::Seeds));
        m.insert("plots".to_string(), Some(SnapshotSection::Plots));
        m.insert("gridplot".to_string(), Some(SnapshotSection::Plots));
        m.insert("listing".to_string(), Some(SnapshotSection::Listings));
        m.insert("merchant".to_string(), Some(SnapshotSection::Merchants));
        m.insert("subusers".to_string(), Some(SnapshotSection::Subusers));
        m.insert("items".to_string(), Some(SnapshotSection::MeFull));
        m.insert("roads".to_string(), Some(SnapshotSection::Roads));
        NamespaceRegistry {
            namespaces: RwLock::new(m),
        }
    })
}

/// Register a new custom assertion namespace (and optional snapshot section hint) at runtime.
pub fn register_custom_namespace(name: impl Into<String>, section: Option<SnapshotSection>) {
    global_ns_registry()
        .namespaces
        .write()
        .insert(name.into(), section);
}

/// Check whether `name` is a registered assertion namespace.
pub fn is_known_namespace(name: &str) -> bool {
    global_ns_registry().namespaces.read().contains_key(name)
}

/// Look up the [`SnapshotSection`] required by a root namespace, if any.
pub fn section_for_namespace(name: &str) -> Option<SnapshotSection> {
    global_ns_registry()
        .namespaces
        .read()
        .get(name)
        .cloned()
        .flatten()
}

/// Return sorted list of all currently registered namespaces.
pub fn registered_namespaces() -> Vec<String> {
    global_ns_registry()
        .namespaces
        .read()
        .keys()
        .cloned()
        .collect()
}

// ============================================================================
// AST Types
// ============================================================================

#[derive(Debug, Clone, PartialEq, Error)]
#[error("{0}")]
pub struct ExprError(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompOp {
    Eq,
    NotEq,
    Gt,
    GtEq,
    Lt,
    LtEq,
}

impl fmt::Display for CompOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Eq => "==",
            Self::NotEq => "!=",
            Self::Gt => ">",
            Self::GtEq => ">=",
            Self::Lt => "<",
            Self::LtEq => "<=",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Plus,
    Minus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinOp {
    Add,
    Sub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FuncKind {
    Delta,
    Before,
}

/// Segment of an attribute/subscript path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PathSeg {
    Key(String),
    Index(i64),
}

impl PathSeg {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Key(s) => Some(s.as_str()),
            Self::Index(_) => None,
        }
    }
}

/// Parsed namespace path such as `wh["A:6,4:0,0"].goods.POTATO.FINE`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AttrPath {
    pub root: String,
    pub segments: Vec<PathSeg>,
}

impl AttrPath {
    pub fn format_display(&self) -> String {
        let mut out = self.root.clone();
        for seg in &self.segments {
            match seg {
                PathSeg::Key(k) if is_simple_ident(k) => {
                    out.push('.');
                    out.push_str(k);
                }
                PathSeg::Key(k) => {
                    out.push_str(&format!("[{k:?}]"));
                }
                PathSeg::Index(idx) => {
                    out.push_str(&format!("[{idx}]"));
                }
            }
        }
        out
    }
}

fn is_simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Literal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Expr {
    Literal(Literal),
    Path(AttrPath),
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        func: FuncKind,
        path: AttrPath,
    },
}

/// Top-level single-comparison AST node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareExpr {
    pub op: CompOp,
    pub left: Expr,
    pub right: Expr,
}

/// Compiled assertion with pre-extracted namespace roots and paths.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledAssertion {
    pub src: String,
    pub expr: CompareExpr,
    pub paths: Vec<AttrPath>,
}

impl CompiledAssertion {
    /// Compile and validate an assertion string (`allow_funcs = false` for `pre`, `true` for `post`).
    pub fn compile(src: &str, allow_funcs: bool) -> Result<Self, ExprError> {
        let trimmed = src.trim();
        if trimmed.is_empty() {
            return Err(ExprError("断言不能为空字符串".to_string()));
        }
        let tokens = tokenize(trimmed)?;
        let mut parser = Parser {
            tokens: &tokens,
            pos: 0,
            allow_funcs,
            depth: 0,
        };
        let expr = parser.parse_top_comparison()?;
        let mut paths = Vec::new();
        collect_expr_paths(&expr.left, &mut paths);
        collect_expr_paths(&expr.right, &mut paths);
        Ok(Self {
            src: trimmed.to_string(),
            expr,
            paths,
        })
    }

    /// Distinct root namespaces referenced in this assertion.
    pub fn roots(&self) -> BTreeSet<String> {
        self.paths.iter().map(|p| p.root.clone()).collect()
    }

    /// Recognize `me.block == "X,Y"` or `"X,Y" == me.block` (including `me["block"]`) and return `"X,Y"`.
    pub fn extract_me_block_eq(&self) -> Option<String> {
        if self.expr.op != CompOp::Eq {
            return None;
        }
        match (&self.expr.left, &self.expr.right) {
            (Expr::Path(p), Expr::Literal(Literal::Str(s))) if is_me_block_path(p) => {
                Some(s.clone())
            }
            (Expr::Literal(Literal::Str(s)), Expr::Path(p)) if is_me_block_path(p) => {
                Some(s.clone())
            }
            _ => None,
        }
    }
}

fn is_me_block_path(p: &AttrPath) -> bool {
    p.root == "me" && p.segments.len() == 1 && p.segments[0].as_str() == Some("block")
}

fn collect_expr_paths(e: &Expr, out: &mut Vec<AttrPath>) {
    match e {
        Expr::Literal(_) => {}
        Expr::Path(p) => out.push(p.clone()),
        Expr::Unary { operand, .. } => collect_expr_paths(operand, out),
        Expr::Binary { left, right, .. } => {
            collect_expr_paths(left, out);
            collect_expr_paths(right, out);
        }
        Expr::Call { path, .. } => out.push(path.clone()),
    }
}

// ============================================================================
// Hand-Written Zero-Dependency Lexer & Recursive-Descent Parser
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    Dot,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Comma,
    Plus,
    Minus,
    Comp(CompOp),
}

fn tokenize(input: &str) -> Result<Vec<Token>, ExprError> {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    // Most tokens are 1 char, so input length is a safe upper bound for the count;
    // pre-allocating avoids repeated reallocation while lexing.
    let mut out = Vec::with_capacity(len);

    while i < len {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '.' => {
                out.push(Token::Dot);
                i += 1;
            }
            '[' => {
                out.push(Token::LBracket);
                i += 1;
            }
            ']' => {
                out.push(Token::RBracket);
                i += 1;
            }
            '(' => {
                out.push(Token::LParen);
                i += 1;
            }
            ')' => {
                out.push(Token::RParen);
                i += 1;
            }
            ',' => {
                out.push(Token::Comma);
                i += 1;
            }
            '+' => {
                out.push(Token::Plus);
                i += 1;
            }
            '-' => {
                out.push(Token::Minus);
                i += 1;
            }
            '=' => {
                if i + 1 < len && chars[i + 1] == '=' {
                    out.push(Token::Comp(CompOp::Eq));
                    i += 2;
                } else {
                    return Err(ExprError(
                        "不支持单等号 '=' 赋值，相等比较请写 '=='".to_string(),
                    ));
                }
            }
            '!' => {
                if i + 1 < len && chars[i + 1] == '=' {
                    out.push(Token::Comp(CompOp::NotEq));
                    i += 2;
                } else {
                    return Err(ExprError("不支持 '!' 一元非运算，不等比较请写 '!='".to_string()));
                }
            }
            '>' => {
                if i + 1 < len && chars[i + 1] == '=' {
                    out.push(Token::Comp(CompOp::GtEq));
                    i += 2;
                } else {
                    out.push(Token::Comp(CompOp::Gt));
                    i += 1;
                }
            }
            '<' => {
                if i + 1 < len && chars[i + 1] == '=' {
                    out.push(Token::Comp(CompOp::LtEq));
                    i += 2;
                } else {
                    out.push(Token::Comp(CompOp::Lt));
                    i += 1;
                }
            }
            '"' | '\'' => {
                let quote = ch;
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < len {
                    let c = chars[i];
                    if c == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if c == '\\' {
                        i += 1;
                        if i >= len {
                            return Err(ExprError("字符串转义未闭合".to_string()));
                        }
                        match chars[i] {
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            '\\' => s.push('\\'),
                            '\'' => s.push('\''),
                            '"' => s.push('"'),
                            'u' => {
                                if i + 4 >= len {
                                    return Err(ExprError("\\uXXXX 转义长度不足".to_string()));
                                }
                                let hex_str: String = chars[i + 1..=i + 4].iter().collect();
                                let cp = u32::from_str_radix(&hex_str, 16).map_err(|_| {
                                    ExprError(format!("非法的 Unicode 转义 \\u{hex_str}"))
                                })?;
                                let decoded = char::from_u32(cp).ok_or_else(|| {
                                    ExprError(format!("无效的 Unicode 码点 \\u{hex_str}"))
                                })?;
                                s.push(decoded);
                                i += 4;
                            }
                            other => s.push(other),
                        }
                        i += 1;
                    } else {
                        s.push(c);
                        i += 1;
                    }
                }
                if !closed {
                    return Err(ExprError(format!("字符串字面量缺少闭合引号 {quote}")));
                }
                out.push(Token::Str(s));
            }
            c if c.is_ascii_digit() => {
                let start = i;
                let mut is_float = false;
                while i < len && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i < len && chars[i] == '.' && i + 1 < len && chars[i + 1].is_ascii_digit() {
                    is_float = true;
                    i += 1;
                    while i < len && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < len && (chars[i] == 'e' || chars[i] == 'E') {
                    is_float = true;
                    i += 1;
                    if i < len && (chars[i] == '+' || chars[i] == '-') {
                        i += 1;
                    }
                    let exp_start = i;
                    while i < len && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == exp_start {
                        return Err(ExprError("科学计数法缺少指数数字".to_string()));
                    }
                }
                let num_str: String = chars[start..i].iter().collect();
                if is_float {
                    let f: f64 = num_str
                        .parse()
                        .map_err(|_| ExprError(format!("非法浮点数 {num_str:?}")))?;
                    if !f.is_finite() {
                        return Err(ExprError(format!("浮点数溢出 {num_str:?}")));
                    }
                    out.push(Token::Float(f));
                } else {
                    let n: i64 = num_str
                        .parse()
                        .map_err(|_| ExprError(format!("非法整数 {num_str:?}")))?;
                    out.push(Token::Int(n));
                }
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                out.push(Token::Ident(ident));
            }
            other => {
                return Err(ExprError(format!("不支持的语法字符 {other:?}")));
            }
        }
    }

    Ok(out)
}

/// Maximum grammar nesting (parens / unary chains) accepted by the parser.
///
/// Every nesting level costs several stack frames (`parse_primary` ->
/// `parse_additive` -> `parse_unary` -> `parse_primary`), so an unbounded
/// attacker-supplied assertion such as `((((...me.x...))))` would overflow the
/// stack. 128 is far beyond anything hand-written while keeping the worst-case
/// frame count small.
const MAX_NESTING_DEPTH: usize = 128;

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    allow_funcs: bool,
    /// Current grammar nesting depth; guarded by [`Parser::enter`]/[`Parser::leave`].
    depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    /// Increment the nesting depth, failing once [`MAX_NESTING_DEPTH`] is exceeded.
    fn enter(&mut self) -> Result<(), ExprError> {
        self.depth += 1;
        if self.depth > MAX_NESTING_DEPTH {
            return Err(ExprError(format!(
                "断言嵌套层数超过上限 {MAX_NESTING_DEPTH}"
            )));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn parse_top_comparison(&mut self) -> Result<CompareExpr, ExprError> {
        let left = self.parse_additive()?;
        let Some(Token::Comp(op)) = self.next().cloned() else {
            return Err(ExprError(
                "必须是单个比较：<左> <==|!=|>=|<=|>|<> <右>".to_string(),
            ));
        };
        let right = self.parse_additive()?;
        if let Some(extra) = self.peek() {
            if matches!(extra, Token::Comp(_)) {
                return Err(ExprError(
                    "不支持链式比较：必须是单个比较 <左> <==|!=|>=|<=|>|<> <右>".to_string(),
                ));
            }
            return Err(ExprError(format!("不支持的尾部语法：{extra:?}")));
        }
        Ok(CompareExpr { op, left, right })
    }

    fn parse_additive(&mut self) -> Result<Expr, ExprError> {
        let mut node = self.parse_unary()?;
        loop {
            let bin_op = match self.peek() {
                Some(Token::Plus) => BinOp::Add,
                Some(Token::Minus) => BinOp::Sub,
                Some(Token::Ident(kw)) if matches!(kw.as_str(), "and" | "or" | "not" | "in") => {
                    return Err(ExprError(format!(
                        "不支持布尔逻辑组合运算符 {kw:?}，请拆成多条独立断言"
                    )));
                }
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            node = Expr::Binary {
                op: bin_op,
                left: Box::new(node),
                right: Box::new(rhs),
            };
        }
        Ok(node)
    }

    fn parse_unary(&mut self) -> Result<Expr, ExprError> {
        match self.peek() {
            Some(Token::Plus) => {
                self.next();
                self.enter()?;
                let operand = self.parse_unary();
                self.leave();
                Ok(Expr::Unary {
                    op: UnaryOp::Plus,
                    operand: Box::new(operand?),
                })
            }
            Some(Token::Minus) => {
                self.next();
                self.enter()?;
                let operand = self.parse_unary();
                self.leave();
                Ok(Expr::Unary {
                    op: UnaryOp::Minus,
                    operand: Box::new(operand?),
                })
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, ExprError> {
        let Some(tok) = self.next().cloned() else {
            return Err(ExprError("表达式不完整（意外结束）".to_string()));
        };
        match tok {
            Token::Int(n) => Ok(Expr::Literal(Literal::Int(n))),
            Token::Float(f) => Ok(Expr::Literal(Literal::Float(f))),
            Token::Str(s) => Ok(Expr::Literal(Literal::Str(s))),
            Token::LParen => {
                self.enter()?;
                let inner = self.parse_additive();
                self.leave();
                let inner = inner?;
                if self.next() != Some(&Token::RParen) {
                    return Err(ExprError("括号未闭合 ')'".to_string()));
                }
                Ok(inner)
            }
            Token::Ident(name) => match name.as_str() {
                "true" | "True" => Ok(Expr::Literal(Literal::Bool(true))),
                "false" | "False" => Ok(Expr::Literal(Literal::Bool(false))),
                "null" | "None" => Ok(Expr::Literal(Literal::Null)),
                "and" | "or" | "not" => Err(ExprError(format!("不支持的语法：{name}"))),
                _ => {
                    if self.peek() == Some(&Token::LParen) {
                        self.next(); // consume '('
                        let func = match name.as_str() {
                            "delta" => FuncKind::Delta,
                            "before" => FuncKind::Before,
                            _ => {
                                return Err(ExprError(format!(
                                    "只允许函数 [\"before\", \"delta\"]，收到 {name:?}"
                                )));
                            }
                        };
                        if !self.allow_funcs {
                            return Err(ExprError("前置断言里不能用 delta()/before()".to_string()));
                        }
                        if self.peek() == Some(&Token::RParen) {
                            return Err(ExprError(
                                "delta()/before() 只接受一个路径参数".to_string(),
                            ));
                        }
                        let Some(Token::Ident(arg_root)) = self.next().cloned() else {
                            return Err(ExprError(
                                "delta()/before() 参数必须是命名空间属性路径".to_string(),
                            ));
                        };
                        let path = self.parse_path_tail(arg_root)?;
                        if self.peek() == Some(&Token::Comma) {
                            return Err(ExprError(
                                "delta()/before() 只接受一个路径参数".to_string(),
                            ));
                        }
                        if self.next() != Some(&Token::RParen) {
                            return Err(ExprError(
                                "delta()/before() 缺少右括号 ')' 或包含非法运算".to_string(),
                            ));
                        }
                        Ok(Expr::Call { func, path })
                    } else {
                        let path = self.parse_path_tail(name)?;
                        Ok(Expr::Path(path))
                    }
                }
            },
            other => Err(ExprError(format!("不支持的语法：{other:?}"))),
        }
    }

    fn parse_path_tail(&mut self, root: String) -> Result<AttrPath, ExprError> {
        if !is_known_namespace(&root) {
            let known = registered_namespaces().join(", ");
            return Err(ExprError(format!(
                "未知命名空间 {root:?}（可用：{known}）"
            )));
        }
        let mut segments = Vec::new();
        loop {
            match self.peek() {
                Some(Token::Dot) => {
                    self.next();
                    let Some(Token::Ident(field)) = self.next().cloned() else {
                        return Err(ExprError("属性访问 '.' 后必须是字段名".to_string()));
                    };
                    segments.push(PathSeg::Key(field));
                }
                Some(Token::LBracket) => {
                    self.next();
                    if self.peek() == Some(&Token::RBracket) {
                        return Err(ExprError(
                            "下标不能为空，例如 wh[\"A:6,4:0,0\"]".to_string(),
                        ));
                    }
                    let seg = match self.next().cloned() {
                        Some(Token::Str(s)) => PathSeg::Key(s),
                        Some(Token::Int(n)) => PathSeg::Index(n),
                        Some(Token::Minus) => match self.next().cloned() {
                            Some(Token::Int(n)) => PathSeg::Index(-n),
                            _ => {
                                return Err(ExprError(
                                    "下标只能是字符串或整数常量，例如 wh[\"A:6,4:0,0\"]".to_string(),
                                ));
                            }
                        },
                        _ => {
                            return Err(ExprError(
                                "下标只能是字符串或整数常量，例如 wh[\"A:6,4:0,0\"]".to_string(),
                            ));
                        }
                    };
                    if self.next() != Some(&Token::RBracket) {
                        return Err(ExprError("下标缺少闭合 ']'".to_string()));
                    }
                    segments.push(seg);
                }
                _ => break,
            }
        }
        Ok(AttrPath { root, segments })
    }
}

// ============================================================================
// Snapshot Data Model
// ============================================================================

/// Normalized `/me` resident fields used by both AST assertions and pre-execution guards.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MeSnapshot {
    pub resident_id: Option<String>,
    pub nickname: Option<String>,
    pub block: Option<String>,
    pub hunger: Option<i64>,
    pub max_hunger: Option<i64>,
    pub sleeping: bool,
    pub sleep_block: Option<String>,
    pub sleep_unlock_at: Option<f64>,
    pub coins: Option<i64>,
    pub tc: Option<i64>,
    pub starved: Option<bool>,
    pub online_status: Option<String>,
    pub permit_sec: i64,
    pub exam_sec: i64,
    pub merchant_banned: Option<bool>,
    pub merchant_ban_sec: i64,
    pub merchant_ban_until: Option<Value>,
    pub auto_pay_tax: Option<bool>,
    pub weight: Option<i64>,
    pub max_weight: Option<i64>,
    pub vehicle_dur: Option<i64>,
    pub vehicle_max_toll: Option<i64>,
    pub backpack_dur: Option<i64>,
    pub recent_meals: Vec<String>,
    pub picky: Map<String, Value>,
    pub trade_unlocked: Option<bool>,
    pub gather_count: Option<i64>,
    pub quest_step: Option<i64>,
    /// Full normalized map for `me.<any_field>` evaluation.
    pub fields: Map<String, Value>,
}

/// Normalized warehouse / world tile grid entry in `wh["<grid_id>"]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GridSnapshot {
    pub grid_id: String,
    pub block: Option<String>,
    pub owner: Option<String>,
    pub building: Option<String>,
    pub capacity: Option<i64>,
    pub relation: String,
    pub public: Option<bool>,
    pub storage_unknown: bool,
    pub ore: i64,
    pub wood: i64,
    pub salt: i64,
    pub fruit: i64,
    pub goods: BTreeMap<String, BTreeMap<String, i64>>,
    pub used: Option<i64>,
    pub tax: Option<Map<String, Value>>,
    pub plot: Option<Map<String, Value>>,
}

impl GridSnapshot {
    pub fn tax_status(&self) -> Option<&str> {
        self.tax
            .as_ref()
            .and_then(|t| t.get("status"))
            .and_then(Value::as_str)
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("grid_id".into(), json!(self.grid_id));
        m.insert("block".into(), json!(self.block));
        m.insert("owner".into(), json!(self.owner));
        m.insert("building".into(), json!(self.building));
        m.insert("capacity".into(), json!(self.capacity));
        m.insert("relation".into(), json!(self.relation));
        m.insert("public".into(), json!(self.public));
        if self.storage_unknown {
            m.insert("storage_unknown".into(), json!(true));
        } else {
            m.insert("ore".into(), json!(self.ore));
            m.insert("wood".into(), json!(self.wood));
            m.insert("salt".into(), json!(self.salt));
            m.insert("fruit".into(), json!(self.fruit));
            m.insert("goods".into(), json!(self.goods));
            m.insert("used".into(), json!(self.used));
        }
        if let Some(tax) = &self.tax {
            m.insert("tax".into(), Value::Object(tax.clone()));
        }
        if let Some(plot) = &self.plot {
            m.insert("plot".into(), Value::Object(plot.clone()));
        }
        Value::Object(m)
    }
}

/// Normalized seed species entry in `seeds["spd_xxx"]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SeedSnapshot {
    pub crop: Option<String>,
    pub quality: Option<String>,
    pub quantity: i64,
    pub remaining_uses: Option<i64>,
    pub used_count: Option<i64>,
    pub max_uses: Option<i64>,
    pub yield_qty: Option<i64>,
    pub gone: bool,
}

impl SeedSnapshot {
    pub fn gone_default() -> Self {
        Self {
            crop: None,
            quality: None,
            quantity: 0,
            remaining_uses: Some(0),
            used_count: None,
            max_uses: None,
            yield_qty: None,
            gone: true,
        }
    }

    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("crop".into(), json!(self.crop));
        m.insert("quantity".into(), json!(self.quantity));
        m.insert("remaining_uses".into(), json!(self.remaining_uses));
        if self.gone {
            m.insert("gone".into(), json!(true));
        } else {
            m.insert("quality".into(), json!(self.quality));
            m.insert("used_count".into(), json!(self.used_count));
            m.insert("max_uses".into(), json!(self.max_uses));
            m.insert("yield".into(), json!(self.yield_qty));
        }
        m
    }
}

/// Normalized trade-post listing entry in `listing["lst_xxx"]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListingSnapshot {
    pub side: Option<String>,
    pub price_coins: Option<i64>,
    pub unit_price: Option<f64>,
    pub quantity: Option<i64>,
    pub status: String,
    pub reserved_for: Option<String>,
    pub seller: Option<String>,
    pub block: Option<String>,
    pub grid: Option<String>,
    pub goods: Option<String>,
    pub quality: Option<String>,
}

impl ListingSnapshot {
    pub fn gone_default() -> Self {
        Self {
            status: "GONE".to_string(),
            ..Self::default()
        }
    }

    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("status".into(), json!(self.status));
        if self.status != "GONE" {
            m.insert("side".into(), json!(self.side));
            m.insert("price_coins".into(), json!(self.price_coins));
            m.insert("unit_price".into(), json!(self.unit_price));
            m.insert("quantity".into(), json!(self.quantity));
            m.insert("reserved_for".into(), json!(self.reserved_for));
            m.insert("seller".into(), json!(self.seller));
            m.insert("block".into(), json!(self.block));
            m.insert("grid".into(), json!(self.grid));
            m.insert("goods".into(), json!(self.goods));
            m.insert("quality".into(), json!(self.quality));
        }
        m
    }
}

/// Normalized NPC merchant order entry in `merchant["mrc_xxx"]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MerchantSnapshot {
    pub block: Option<String>,
    pub status: String,
    pub item: Option<String>,
    pub quantity: Option<i64>,
    pub min_quality: Option<String>,
    pub round: Option<i64>,
    pub remaining_sec: Option<i64>,
}

impl MerchantSnapshot {
    pub fn gone_default() -> Self {
        Self {
            status: "GONE".to_string(),
            ..Self::default()
        }
    }

    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("status".into(), json!(self.status));
        if self.status != "GONE" {
            m.insert("block".into(), json!(self.block));
            m.insert("item".into(), json!(self.item));
            m.insert("quantity".into(), json!(self.quantity));
            m.insert("min_quality".into(), json!(self.min_quality));
            m.insert("round".into(), json!(self.round));
            m.insert("remaining_sec".into(), json!(self.remaining_sec));
        }
        m
    }
}

/// Complete point-in-time snapshot used for assertion evaluation and guard verification.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub me: MeSnapshot,
    pub inv: Option<BTreeMap<String, i64>>,
    pub goods: Option<BTreeMap<String, BTreeMap<String, i64>>>,
    pub wh: BTreeMap<String, GridSnapshot>,
    pub grids_complete: bool,
    pub owned: Option<BTreeMap<String, bool>>,
    pub seeds: Option<BTreeMap<String, SeedSnapshot>>,
    pub seedq: Option<BTreeMap<String, i64>>,
    pub plots: Option<BTreeMap<String, Map<String, Value>>>,
    pub gridplot: Option<BTreeMap<String, Map<String, Value>>>,
    pub listings: Option<BTreeMap<String, ListingSnapshot>>,
    pub merchants: Option<BTreeMap<String, MerchantSnapshot>>,
    pub subusers: Option<BTreeMap<String, Map<String, Value>>>,
    pub items: Option<BTreeMap<String, Map<String, Value>>>,
    pub reclaim_sites: Vec<Value>,
    pub system_notice: Option<Value>,
    pub transfers_in: Option<Vec<Value>>,
    pub adjacent_roads: Option<BTreeMap<String, i64>>,
    pub road_tolls: BTreeMap<(String, String), i64>,
    pub custom: BTreeMap<String, Value>,
}

impl Snapshot {
    /// Normalize a `GET /me` JSON response into an initial [`Snapshot`].
    pub fn from_me_json(me: &Value) -> Self {
        let mut snap = Self::default();
        let Some(obj) = me.as_object() else {
            return snap;
        };

        let inv_obj = obj.get("inventory").and_then(Value::as_object);
        let gp_obj = obj.get("gather_permit").and_then(Value::as_object);
        let ms_obj = obj.get("merchant_status").and_then(Value::as_object);

        // Parse `equipped` whether object `{"vehicle": {...}}` or array `[{"slot": "vehicle", ...}]`
        let mut eq_by_slot: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        if let Some(eq_val) = obj.get("equipped") {
            if let Some(eq_map) = eq_val.as_object() {
                for (slot, item) in eq_map {
                    if let Some(it_obj) = item.as_object() {
                        eq_by_slot.insert(slot.clone(), it_obj.clone());
                    }
                }
            } else if let Some(eq_arr) = eq_val.as_array() {
                for item in eq_arr {
                    let Some(it_obj) = item.as_object() else {
                        tracing::warn!(target: "wt_wo::expr", item = %item, "equipped 数组条目不是对象，已跳过");
                        continue;
                    };
                    let Some(slot) = it_obj.get("slot").and_then(Value::as_str) else {
                        tracing::warn!(target: "wt_wo::expr", item = %item, "equipped 数组条目缺少字符串 slot 字段，已跳过");
                        continue;
                    };
                    eq_by_slot.insert(slot.to_string(), it_obj.clone());
                }
            }
        }
        let veh_obj = eq_by_slot.get("vehicle");
        let bp_obj = eq_by_slot.get("backpack");

        let online_status = obj
            .get("online_status")
            .or_else(|| obj.get("status"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let voluntary_offline = obj
            .get("voluntary_offline")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sleeping = voluntary_offline
            || online_status
                .as_deref()
                .map_or(false, |s| s.eq_ignore_ascii_case("SLEEPING"));

        let permit_sec = gp_obj
            .filter(|g| g.get("active").and_then(Value::as_bool).unwrap_or(false))
            .map(|g| as_i64_or_zero(g.get("remaining_sec")))
            .unwrap_or(0);

        let exam_sec = ms_obj
            .filter(|m| m.get("exam_valid").and_then(Value::as_bool).unwrap_or(false))
            .map(|m| as_i64_or_zero(m.get("exam_remaining_sec")))
            .unwrap_or(0);
        let merchant_banned = ms_obj.and_then(|m| m.get("banned")).and_then(Value::as_bool);
        let merchant_ban_sec = ms_obj
            .filter(|m| m.get("banned").and_then(Value::as_bool).unwrap_or(false))
            .map(|m| as_i64_or_zero(m.get("ban_remaining_sec")))
            .unwrap_or(0);
        let merchant_ban_until = ms_obj.and_then(|m| m.get("ban_until")).cloned();

        let auto_pay_tax = match obj.get("land_tax_auto_pay") {
            Some(Value::Object(m)) => m.get("enabled").and_then(Value::as_bool),
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        };

        let recent_meals: Vec<String> = obj
            .get("recent_meals")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let picky = obj
            .get("picky_eater_penalties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let quest_step = obj
            .get("active_quests")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter().find_map(|q| {
                    let qm = q.as_object()?;
                    if qm.get("quest_type").and_then(Value::as_str) == Some("MAIN_WELCOME") {
                        Some(as_i64_or_zero(qm.get("current_step")))
                    } else {
                        None
                    }
                })
            });

        let hunger = as_opt_i64(obj.get("hunger"));
        let mut ms = MeSnapshot {
            resident_id: obj
                .get("resident_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            nickname: obj
                .get("nickname")
                .and_then(Value::as_str)
                .map(str::to_string),
            block: obj
                .get("current_block")
                .and_then(Value::as_str)
                .map(str::to_string),
            hunger,
            max_hunger: as_opt_i64(obj.get("max_hunger")),
            sleeping,
            sleep_block: obj
                .get("sleep_block_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            sleep_unlock_at: as_opt_f64(obj.get("sleep_unlock_at")),
            coins: as_opt_i64(obj.get("coins")),
            tc: as_opt_i64(obj.get("travel_credit")),
            starved: obj.get("starved_offline").and_then(Value::as_bool),
            online_status,
            permit_sec,
            exam_sec,
            merchant_banned,
            merchant_ban_sec,
            merchant_ban_until,
            auto_pay_tax,
            weight: inv_obj.and_then(|i| as_opt_i64(i.get("used_weight"))),
            max_weight: inv_obj.and_then(|i| as_opt_i64(i.get("max_weight"))),
            vehicle_dur: veh_obj.and_then(|v| as_opt_i64(v.get("durability"))),
            vehicle_max_toll: veh_obj.and_then(|v| as_opt_i64(v.get("max_toll"))),
            backpack_dur: bp_obj.and_then(|v| as_opt_i64(v.get("durability"))),
            recent_meals,
            picky,
            trade_unlocked: obj.get("trade_unlocked").and_then(Value::as_bool),
            gather_count: obj.contains_key("gather_count").then(|| as_i64_or_zero(obj.get("gather_count"))),
            quest_step,
            fields: Map::new(),
        };
        ms.sync_fields();
        snap.me = ms;

        // Inventory & cargo goods
        if let Some(inv) = inv_obj {
            let mut inv_map = BTreeMap::new();
            inv_map.insert("ore".into(), as_i64_or_zero(inv.get("ORE")));
            inv_map.insert("wood".into(), as_i64_or_zero(inv.get("WOOD")));
            inv_map.insert("salt".into(), as_i64_or_zero(inv.get("SALT")));
            inv_map.insert("fruit".into(), as_i64_or_zero(inv.get("FRUIT")));
            snap.inv = Some(inv_map);
            snap.goods = Some(parse_goods_counts(inv.get("cargo")));
        }

        // Starter warehouse + owned/authorized grids
        if let Some(sw) = obj.get("starter_warehouse").and_then(Value::as_object) {
            if let Some(gid) = sw.get("grid_id").and_then(Value::as_str) {
                snap.wh.insert(gid.to_string(), parse_grid_entry(sw, "starter"));
            }
        }
        let mut complete = false;
        for (key, rel) in [("owned_grids", "owned"), ("authorized_grids", "authorized")] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                complete = true;
                for g in arr {
                    if let Some(gm) = g.as_object() {
                        if let Some(gid) = gm.get("grid_id").and_then(Value::as_str) {
                            snap.wh.insert(gid.to_string(), parse_grid_entry(gm, rel));
                        }
                    }
                }
            }
        }
        snap.grids_complete = complete;
        if complete {
            snap.rebuild_owned();
        }

        if let Some(seeds_arr) = obj.get("seeds").and_then(Value::as_array) {
            snap.ingest_seeds(seeds_arr);
        }
        if let Some(plots_arr) = obj.get("farm_plots").and_then(Value::as_array) {
            snap.ingest_plots(plots_arr);
        }
        if let Some(sub_arr) = obj.get("subusers").and_then(Value::as_array) {
            snap.ingest_subusers(sub_arr);
        }
        if obj.contains_key("items") || obj.contains_key("equipped") {
            let mut imap: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
            if let Some(it_arr) = obj.get("items").and_then(Value::as_array) {
                for it in it_arr {
                    if let Some(im) = it.as_object() {
                        if let Some(iid) = im.get("item_id").and_then(Value::as_str) {
                            let mut entry = im.clone();
                            entry.insert("exists".into(), json!(true));
                            imap.insert(iid.to_string(), entry);
                        }
                    }
                }
            }
            for (slot, eq_m) in &eq_by_slot {
                if let Some(iid) = eq_m.get("item_id").and_then(Value::as_str) {
                    let mut entry = eq_m.clone();
                    entry.entry("slot".to_string()).or_insert_with(|| json!(slot));
                    entry.insert("equipped".into(), json!(true));
                    entry.insert("exists".into(), json!(true));
                    imap.insert(iid.to_string(), entry);
                }
            }
            if obj.get("items").is_some() {
                snap.items = Some(imap);
            }
        }
        if let Some(rec_arr) = obj.get("reclaim_sites").and_then(Value::as_array) {
            snap.reclaim_sites = rec_arr.iter().filter(|x| x.is_object()).cloned().collect();
        }
        if let Some(ntc) = obj.get("system_notice").filter(|v| v.is_object()) {
            let unread = ntc
                .get("unread_count")
                .and_then(Value::as_i64)
                .unwrap_or(1);
            if unread > 0 {
                snap.system_notice = Some(ntc.clone());
            }
        }

        snap
    }

    /// Synchronize `owned` map from `wh` and `me.resident_id` (excludes `starter:`).
    pub fn rebuild_owned(&mut self) {
        let mut owned = BTreeMap::new();
        if let Some(rid) = self.me.resident_id.as_deref() {
            for (gid, g) in &self.wh {
                if !gid.starts_with("starter:") && g.owner.as_deref() == Some(rid) {
                    owned.insert(gid.clone(), true);
                }
            }
        }
        self.owned = Some(owned);
    }

    /// Simulate waking up at `sleep_block` during `--dry-run`.
    pub fn simulate_dry_wake(&mut self) {
        self.me.sleeping = false;
        if self.me.block.is_none() {
            self.me.block = self.me.sleep_block.clone();
        }
        self.me.sync_fields();
    }

    pub fn ingest_grids(&mut self, list: &[Value]) {
        for g in list {
            if let Some(gm) = g.as_object() {
                if let Some(gid) = gm.get("grid_id").and_then(Value::as_str) {
                    let rel = gm
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or("owned");
                    let entry = parse_grid_entry(gm, rel);
                    if let Some(plot_map) = &entry.plot {
                        if let Some(gp) = &mut self.gridplot {
                            gp.insert(gid.to_string(), plot_map.clone());
                        }
                    }
                    self.wh.insert(gid.to_string(), entry);
                }
            }
        }
        self.rebuild_owned();
    }

    pub fn ingest_seeds(&mut self, list: &[Value]) {
        let mut seeds = BTreeMap::new();
        let mut seedq = BTreeMap::new();
        for item in list {
            let Some(m) = item.as_object() else { continue };
            let Some(sp_id) = m.get("species_id").and_then(Value::as_str) else {
                continue;
            };
            let crop = m
                .get("crop_code")
                .and_then(Value::as_str)
                .map(str::to_string);
            let qty = as_i64_or_zero(m.get("quantity"));
            if let Some(c) = &crop {
                *seedq.entry(c.clone()).or_insert(0) += qty;
            }
            seeds.insert(
                sp_id.to_string(),
                SeedSnapshot {
                    crop,
                    quality: m
                        .get("quality_tier")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    quantity: qty,
                    remaining_uses: as_opt_i64(m.get("remaining_uses")),
                    used_count: as_opt_i64(m.get("used_count")),
                    max_uses: as_opt_i64(m.get("max_uses")),
                    yield_qty: as_opt_i64(m.get("yield_qty")),
                    gone: false,
                },
            );
        }
        self.seeds = Some(seeds);
        self.seedq = Some(seedq);
    }

    pub fn ingest_plots(&mut self, list: &[Value]) {
        let mut plots = BTreeMap::new();
        let mut gridplot = BTreeMap::new();
        // Also seed `gridplot` from any `farm_plot` embedded inside `wh` grids
        for (gid, g) in &self.wh {
            if let Some(fp) = &g.plot {
                gridplot.insert(gid.clone(), fp.clone());
            }
        }
        for item in list {
            let Some(m) = item.as_object() else { continue };
            let Some(pid) = m.get("plot_id").and_then(Value::as_str) else {
                continue;
            };
            let pe = parse_plot_entry(m);
            if let Some(gid) = pe.get("grid").and_then(Value::as_str) {
                gridplot.insert(gid.to_string(), pe.clone());
            }
            plots.insert(pid.to_string(), pe);
        }
        self.plots = Some(plots);
        self.gridplot = Some(gridplot);
    }

    pub fn ingest_listings(&mut self, found: BTreeMap<String, ListingSnapshot>) {
        self.listings = Some(found);
    }

    pub fn ingest_merchants(&mut self, found: BTreeMap<String, MerchantSnapshot>) {
        self.merchants = Some(found);
    }

    pub fn ingest_subusers(&mut self, list: &[Value]) {
        let mut map = self.subusers.take().unwrap_or_default();
        for item in list {
            let Some(m) = item.as_object() else { continue };
            let Some(sid) = m
                .get("subuser_id")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            map.insert(sid.to_string(), parse_subuser_entry(m, sid));
        }
        self.subusers = Some(map);
    }

    /// Produce the compact receipt snapshot JSON keeping only referenced `wh` grids.
    pub fn to_receipt_json(&self, referenced_grids: &BTreeSet<String>) -> Value {
        let mut out = Map::new();
        out.insert("me".into(), Value::Object(self.me.fields.clone()));
        if let Some(inv) = &self.inv {
            out.insert("inv".into(), json!(inv));
        }
        if let Some(goods) = &self.goods {
            out.insert("goods".into(), json!(goods));
        }
        let mut wh_filtered = Map::new();
        for gid in referenced_grids {
            if let Some(g) = self.wh.get(gid) {
                wh_filtered.insert(gid.clone(), g.to_json());
            }
        }
        out.insert("wh".into(), Value::Object(wh_filtered));
        if let Some(owned) = &self.owned {
            out.insert("owned".into(), json!(owned));
        }
        if let Some(seeds) = &self.seeds {
            let sm: Map<String, Value> = seeds
                .iter()
                .map(|(k, v)| (k.clone(), Value::Object(v.to_map())))
                .collect();
            out.insert("seeds".into(), Value::Object(sm));
        }
        if let Some(seedq) = &self.seedq {
            out.insert("seedq".into(), json!(seedq));
        }
        if let Some(plots) = &self.plots {
            out.insert("plots".into(), json!(plots));
        }
        if let Some(gridplot) = &self.gridplot {
            out.insert("gridplot".into(), json!(gridplot));
        }
        if let Some(listings) = &self.listings {
            let lm: Map<String, Value> = listings
                .iter()
                .map(|(k, v)| (k.clone(), Value::Object(v.to_map())))
                .collect();
            out.insert("listing".into(), Value::Object(lm));
        }
        if let Some(merchants) = &self.merchants {
            let mm: Map<String, Value> = merchants
                .iter()
                .map(|(k, v)| (k.clone(), Value::Object(v.to_map())))
                .collect();
            out.insert("merchant".into(), Value::Object(mm));
        }
        if let Some(subusers) = &self.subusers {
            out.insert("subusers".into(), json!(subusers));
        }
        if let Some(items) = &self.items {
            out.insert("items".into(), json!(items));
        }
        if !self.reclaim_sites.is_empty() {
            out.insert("reclaim_sites".into(), json!(self.reclaim_sites));
        }
        if let Some(roads) = &self.adjacent_roads {
            out.insert("roads".into(), json!(roads));
        }
        for (ck, cv) in &self.custom {
            out.insert(ck.clone(), cv.clone());
        }
        Value::Object(out)
    }
}

impl MeSnapshot {
    pub fn sync_fields(&mut self) {
        let mut m = Map::new();
        m.insert("resident_id".into(), json!(self.resident_id));
        m.insert("nickname".into(), json!(self.nickname));
        m.insert("block".into(), json!(self.block));
        m.insert("hunger".into(), json!(self.hunger));
        m.insert("satiety".into(), json!(self.hunger));
        m.insert("max_hunger".into(), json!(self.max_hunger));
        m.insert("sleeping".into(), json!(self.sleeping));
        m.insert("sleep_block".into(), json!(self.sleep_block));
        m.insert("sleep_unlock_at".into(), json!(self.sleep_unlock_at));
        m.insert("coins".into(), json!(self.coins));
        m.insert("tc".into(), json!(self.tc));
        m.insert("travel_credit".into(), json!(self.tc));
        m.insert("starved".into(), json!(self.starved));
        m.insert("online_status".into(), json!(self.online_status));
        m.insert("permit_sec".into(), json!(self.permit_sec));
        m.insert("exam_sec".into(), json!(self.exam_sec));
        m.insert("merchant_banned".into(), json!(self.merchant_banned));
        m.insert("merchant_ban_sec".into(), json!(self.merchant_ban_sec));
        m.insert(
            "merchant_ban_until".into(),
            self.merchant_ban_until.clone().unwrap_or(Value::Null),
        );
        m.insert("auto_pay_tax".into(), json!(self.auto_pay_tax));
        m.insert("weight".into(), json!(self.weight));
        m.insert("max_weight".into(), json!(self.max_weight));
        m.insert("vehicle_dur".into(), json!(self.vehicle_dur));
        m.insert("vehicle_max_toll".into(), json!(self.vehicle_max_toll));
        m.insert("backpack_dur".into(), json!(self.backpack_dur));
        m.insert("recent_meals".into(), json!(self.recent_meals));
        m.insert("picky".into(), Value::Object(self.picky.clone()));
        m.insert("trade_unlocked".into(), json!(self.trade_unlocked));
        m.insert("gather_count".into(), json!(self.gather_count));
        m.insert("quest_step".into(), json!(self.quest_step));
        self.fields = m;
    }
}

// ============================================================================
// Snapshot Parsing Helpers
// ============================================================================

pub fn as_i64_or_zero(v: Option<&Value>) -> i64 {
    as_opt_i64(v).unwrap_or(0)
}

pub fn as_opt_i64(v: Option<&Value>) -> Option<i64> {
    let val = v?;
    if let Some(n) = val.as_i64() {
        return Some(n);
    }
    if let Some(u) = val.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() {
            return Some(f as i64);
        }
    }
    if let Some(s) = val.as_str() {
        if let Ok(n) = s.trim().parse::<i64>() {
            return Some(n);
        }
    }
    None
}

pub fn as_opt_f64(v: Option<&Value>) -> Option<f64> {
    let val = v?;
    if let Some(f) = val.as_f64() {
        return f.is_finite().then_some(f);
    }
    if let Some(s) = val.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            return f.is_finite().then_some(f);
        }
    }
    None
}

pub fn parse_goods_counts(val: Option<&Value>) -> BTreeMap<String, BTreeMap<String, i64>> {
    let mut out: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        let Some(m) = item.as_object() else { continue };
        let Some(code) = m
            .get("goods_code")
            .or_else(|| m.get("code"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let tier = m
            .get("quality_tier")
            .or_else(|| m.get("quality"))
            .and_then(Value::as_str)
            .unwrap_or("NORMAL");
        let qty = as_i64_or_zero(m.get("quantity").or_else(|| m.get("qty")));
        *out.entry(code.to_string())
            .or_default()
            .entry(tier.to_string())
            .or_insert(0) += qty;
    }
    out
}

pub fn parse_grid_entry(gm: &Map<String, Value>, default_rel: &str) -> GridSnapshot {
    let gid = gm
        .get("grid_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let relation = gm
        .get("relation")
        .and_then(Value::as_str)
        .unwrap_or(default_rel)
        .to_string();
    let mut snap = GridSnapshot {
        grid_id: gid,
        block: gm
            .get("block_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        owner: gm
            .get("owner_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        building: gm
            .get("building_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        capacity: as_opt_i64(gm.get("capacity")),
        relation,
        public: gm.get("public_access").and_then(Value::as_bool),
        storage_unknown: true,
        ore: 0,
        wood: 0,
        salt: 0,
        fruit: 0,
        goods: BTreeMap::new(),
        used: None,
        tax: None,
        plot: None,
    };

    if let Some(st) = gm.get("storage").and_then(Value::as_object) {
        snap.storage_unknown = false;
        snap.ore = as_i64_or_zero(st.get("ORE"));
        snap.wood = as_i64_or_zero(st.get("WOOD"));
        snap.salt = as_i64_or_zero(st.get("SALT"));
        snap.fruit = as_i64_or_zero(st.get("FRUIT"));
        snap.goods = parse_goods_counts(st.get("goods"));
        snap.used = as_opt_i64(st.get("used")).or_else(|| {
            let goods_sum: i64 = snap.goods.values().flat_map(|m| m.values()).sum();
            Some(snap.ore + snap.wood + snap.salt + snap.fruit + goods_sum)
        });
    }

    if let Some(tax_obj) = gm.get("tax").and_then(Value::as_object) {
        snap.tax = Some(tax_obj.clone());
    } else if gm.contains_key("tax_status") {
        let mut tm = Map::new();
        tm.insert(
            "status".into(),
            gm.get("tax_status").cloned().unwrap_or(Value::Null),
        );
        tm.insert(
            "total_due_now".into(),
            gm.get("total_due_now").cloned().unwrap_or(Value::Null),
        );
        snap.tax = Some(tm);
    }

    if let Some(fp) = gm.get("farm_plot").and_then(Value::as_object) {
        snap.plot = Some(parse_plot_entry(fp));
    }

    snap
}

pub fn parse_plot_entry(pm: &Map<String, Value>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(
        "plot_id".into(),
        pm.get("plot_id").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "grid".into(),
        pm.get("grid_id").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "crop".into(),
        pm.get("crop_code").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "status".into(),
        pm.get("status").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "remaining_sec".into(),
        pm.get("remaining_sec").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "ready_at".into(),
        pm.get("ready_at").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "yield".into(),
        pm.get("yield_qty").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "planter".into(),
        pm.get("planter_id").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "owner".into(),
        pm.get("owner_id").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "public".into(),
        pm.get("is_public_land").cloned().unwrap_or(Value::Null),
    );
    m.insert(
        "species".into(),
        pm.get("species_id").cloned().unwrap_or(Value::Null),
    );
    for extra_key in [
        "harvests_remaining",
        "max_harvests",
        "ready_cycles",
        "choppable_for_wood",
        "is_perennial",
    ] {
        if let Some(v) = pm.get(extra_key).filter(|v| !v.is_null()) {
            m.insert(extra_key.into(), v.clone());
        }
    }
    m
}

pub fn parse_listing_entry(it: &Map<String, Value>) -> ListingSnapshot {
    let price = as_opt_i64(it.get("price_coins"));
    let qty = as_opt_i64(it.get("quantity"));
    let unit_price = as_opt_f64(it.get("unit_price")).or_else(|| {
        let p = price? as f64;
        let q = qty.unwrap_or(1).max(1) as f64;
        Some(((p / q) * 100.0).round() / 100.0)
    });
    let goods = it
        .get("goods_code")
        .or_else(|| it.get("resource_type"))
        .or_else(|| it.get("seed_crop_code"))
        .or_else(|| it.get("item_recipe_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let quality = it
        .get("goods_quality")
        .or_else(|| it.get("seed_quality_tier"))
        .and_then(Value::as_str)
        .map(str::to_string);
    ListingSnapshot {
        side: it.get("side").and_then(Value::as_str).map(str::to_string),
        price_coins: price,
        unit_price,
        quantity: qty,
        status: it
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("OPEN")
            .to_string(),
        reserved_for: it
            .get("reserved_for_resident_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        seller: it
            .get("seller_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        block: it
            .get("block_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        grid: it
            .get("grid_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        goods,
        quality,
    }
}

pub fn parse_merchant_entry(m: &Map<String, Value>) -> MerchantSnapshot {
    MerchantSnapshot {
        block: m
            .get("block_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: m
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("BIDDING")
            .to_string(),
        item: m
            .get("item_code")
            .and_then(Value::as_str)
            .map(str::to_string),
        quantity: as_opt_i64(m.get("quantity")),
        min_quality: m
            .get("min_quality")
            .and_then(Value::as_str)
            .map(str::to_string),
        round: as_opt_i64(m.get("round_no")),
        remaining_sec: as_opt_i64(m.get("bidding_remaining_sec")),
    }
}

pub fn parse_subuser_entry(m: &Map<String, Value>, sid: &str) -> Map<String, Value> {
    let mut out = m.clone();
    out.insert("subuser_id".into(), json!(sid));
    out.insert("exists".into(), json!(true));
    let status = m
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("ACTIVE")
        .to_string();
    out.insert("status".into(), json!(status));
    let level = as_opt_i64(m.get("level").or_else(|| m.get("lv"))).unwrap_or(1);
    out.insert("level".into(), json!(level));
    let star = as_opt_i64(m.get("star").or_else(|| m.get("stars")).or_else(|| m.get("tier")))
        .unwrap_or(1);
    out.insert("star".into(), json!(star));
    if let Some(b) = m.get("bound").or_else(|| m.get("is_bound")).and_then(Value::as_bool) {
        out.insert("bound".into(), json!(b));
    }
    if let Some(code) = m
        .get("species_code")
        .or_else(|| m.get("code"))
        .or_else(|| m.get("species"))
        .and_then(Value::as_str)
    {
        out.insert("species".into(), json!(code));
        out.insert("code".into(), json!(code));
    }
    out
}

// ============================================================================
// Evaluation Engine (`EvalValue` & `evaluate_assertion`)
// ============================================================================

/// Runtime value produced during AST evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum EvalValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Json(Value),
    Unknown(String),
}

impl EvalValue {
    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Self::Int(i)
                } else if let Some(u) = n.as_u64() {
                    i64::try_from(u)
                        .map(Self::Int)
                        .unwrap_or_else(|_| Self::Float(u as f64))
                } else {
                    Self::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            Value::String(s) => Self::Str(s.clone()),
            other => Self::Json(other.clone()),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(n) => json!(*n),
            Self::Float(f) => json!(*f),
            Self::Str(s) => Value::String(s.clone()),
            Self::Json(v) => v.clone(),
            Self::Unknown(reason) => Value::String(format!("UNKNOWN: {reason}")),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }
}

/// Evaluate a [`CompiledAssertion`] against `cur` (and optional `before` snapshot for `delta`/`before`).
pub fn evaluate_assertion(
    assertion: &CompiledAssertion,
    cur: &Snapshot,
    before: Option<&Snapshot>,
) -> EvalOutcome {
    let left = eval_expr(&assertion.expr.left, cur, before);
    if let EvalValue::Unknown(reason) = left {
        return EvalOutcome {
            expr: assertion.src.clone(),
            ok: None,
            left: None,
            right: None,
            error: Some(format!("UNKNOWN: {reason}")),
        };
    }
    let right = eval_expr(&assertion.expr.right, cur, before);
    if let EvalValue::Unknown(reason) = right {
        return EvalOutcome {
            expr: assertion.src.clone(),
            ok: None,
            left: None,
            right: None,
            error: Some(format!("UNKNOWN: {reason}")),
        };
    }

    match compare_values(assertion.expr.op, &left, &right) {
        Ok(ok) => EvalOutcome {
            expr: assertion.src.clone(),
            ok: Some(ok),
            left: Some(left.to_json()),
            right: Some(right.to_json()),
            error: None,
        },
        Err(reason) => EvalOutcome {
            expr: assertion.src.clone(),
            ok: None,
            left: None,
            right: None,
            error: Some(format!("UNKNOWN: {reason}")),
        },
    }
}

fn compare_values(op: CompOp, left: &EvalValue, right: &EvalValue) -> Result<bool, String> {
    match op {
        CompOp::Eq | CompOp::NotEq => {
            let eq = match (left, right) {
                (EvalValue::Int(a), EvalValue::Int(b)) => a == b,
                (EvalValue::Int(a), EvalValue::Float(b)) => (*a as f64) == *b,
                (EvalValue::Float(a), EvalValue::Int(b)) => *a == (*b as f64),
                (EvalValue::Float(a), EvalValue::Float(b)) => a == b,
                (EvalValue::Bool(a), EvalValue::Bool(b)) => a == b,
                (EvalValue::Str(a), EvalValue::Str(b)) => a == b,
                (EvalValue::Null, EvalValue::Null) => true,
                (EvalValue::Json(a), EvalValue::Json(b)) => a == b,
                _ => false,
            };
            Ok(if op == CompOp::Eq { eq } else { !eq })
        }
        CompOp::Gt | CompOp::GtEq | CompOp::Lt | CompOp::LtEq => {
            match (left, right) {
                (EvalValue::Int(a), EvalValue::Int(b)) => Ok(match op {
                    CompOp::Gt => a > b,
                    CompOp::GtEq => a >= b,
                    CompOp::Lt => a < b,
                    CompOp::LtEq => a <= b,
                    _ => unreachable!(),
                }),
                _ => {
                    let (Some(a), Some(b)) = (left.as_f64(), right.as_f64()) else {
                        return Err(format!(
                            "无法比较 {} 与 {}",
                            left.to_json(),
                            right.to_json()
                        ));
                    };
                    Ok(match op {
                        CompOp::Gt => a > b,
                        CompOp::GtEq => a >= b,
                        CompOp::Lt => a < b,
                        CompOp::LtEq => a <= b,
                        _ => unreachable!(),
                    })
                }
            }
        }
    }
}

fn eval_expr(expr: &Expr, cur: &Snapshot, before: Option<&Snapshot>) -> EvalValue {
    match expr {
        Expr::Literal(lit) => match lit {
            Literal::Null => EvalValue::Null,
            Literal::Bool(b) => EvalValue::Bool(*b),
            Literal::Int(n) => EvalValue::Int(*n),
            Literal::Float(f) => EvalValue::Float(*f),
            Literal::Str(s) => EvalValue::Str(s.clone()),
        },
        Expr::Path(path) => resolve_path(path, cur),
        Expr::Unary { op, operand } => {
            let v = eval_expr(operand, cur, before);
            match v {
                EvalValue::Unknown(_) => v,
                EvalValue::Int(n) => match op {
                    UnaryOp::Plus => EvalValue::Int(n),
                    UnaryOp::Minus => EvalValue::Int(-n),
                },
                EvalValue::Float(f) => match op {
                    UnaryOp::Plus => EvalValue::Float(f),
                    UnaryOp::Minus => EvalValue::Float(-f),
                },
                _ => EvalValue::Unknown("一元运算对象不是数字".to_string()),
            }
        }
        Expr::Binary { op, left, right } => {
            let a = eval_expr(left, cur, before);
            if matches!(a, EvalValue::Unknown(_)) {
                return a;
            }
            let b = eval_expr(right, cur, before);
            if matches!(b, EvalValue::Unknown(_)) {
                return b;
            }
            add_sub_values(*op, &a, &b)
        }
        Expr::Call { func, path } => {
            let Some(bef) = before else {
                return EvalValue::Unknown("没有执行前快照".to_string());
            };
            match func {
                FuncKind::Before => resolve_path(path, bef),
                FuncKind::Delta => {
                    let cur_v = resolve_path(path, cur);
                    if matches!(cur_v, EvalValue::Unknown(_)) {
                        return cur_v;
                    }
                    let bef_v = resolve_path(path, bef);
                    if matches!(bef_v, EvalValue::Unknown(_)) {
                        return bef_v;
                    }
                    match (&cur_v, &bef_v) {
                        (EvalValue::Int(a), EvalValue::Int(b)) => EvalValue::Int(a - b),
                        _ => {
                            let (Some(a), Some(b)) = (cur_v.as_f64(), bef_v.as_f64()) else {
                                return EvalValue::Unknown(format!(
                                    "delta({}) 不是数字",
                                    path.format_display()
                                ));
                            };
                            EvalValue::Float(a - b)
                        }
                    }
                }
            }
        }
    }
}

fn add_sub_values(op: BinOp, a: &EvalValue, b: &EvalValue) -> EvalValue {
    match (a, b) {
        (EvalValue::Int(x), EvalValue::Int(y)) => match op {
            BinOp::Add => EvalValue::Int(x + y),
            BinOp::Sub => EvalValue::Int(x - y),
        },
        _ => {
            let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) else {
                return EvalValue::Unknown("加减运算对象不是数字".to_string());
            };
            match op {
                BinOp::Add => EvalValue::Float(x + y),
                BinOp::Sub => EvalValue::Float(x - y),
            }
        }
    }
}

/// Resolve an [`AttrPath`] against a [`Snapshot`], applying legacy compatibility rewrites and
/// per-namespace default/unknown semantics.
pub fn resolve_path(orig_path: &AttrPath, snap: &Snapshot) -> EvalValue {
    // 1. Compatibility rewrites on `me.*`:
    //    - `me.ore/wood/salt/fruit` -> `inv.<res>`
    //    - `me.inv/goods/seeds/seedq/subusers.*` -> strip `me.`
    let rewritten: AttrPath;
    let path = if orig_path.root == "me" && !orig_path.segments.is_empty() {
        if let Some(first) = orig_path.segments[0].as_str() {
            let fl = first.to_ascii_lowercase();
            if orig_path.segments.len() == 1
                && matches!(fl.as_str(), "ore" | "wood" | "salt" | "fruit")
            {
                rewritten = AttrPath {
                    root: "inv".to_string(),
                    segments: vec![PathSeg::Key(fl)],
                };
                &rewritten
            } else if orig_path.segments.len() >= 2
                && matches!(
                    first,
                    "inv" | "goods" | "seeds" | "seedq" | "subusers" | "items" | "roads"
                )
            {
                rewritten = AttrPath {
                    root: first.to_string(),
                    segments: orig_path.segments[1..].to_vec(),
                };
                &rewritten
            } else {
                orig_path
            }
        } else {
            orig_path
        }
    } else {
        orig_path
    };

    let root = if path.root == "grid" {
        "wh"
    } else {
        path.root.as_str()
    };

    match root {
        "me" => resolve_json_segments(&Value::Object(snap.me.fields.clone()), &path.segments, path),
        "inv" => {
            let Some(inv) = &snap.inv else {
                return EvalValue::Unknown("inv（本次快照没取到背包库存）".to_string());
            };
            resolve_counts_depth1(inv, &path.segments, true, path)
        }
        "goods" => {
            let Some(goods) = &snap.goods else {
                return EvalValue::Unknown("goods（本次快照没取到随身货物）".to_string());
            };
            resolve_counts_depth2(goods, &path.segments, path)
        }
        "wh" => {
            let Some(gid) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            let Some(grid) = snap.wh.get(gid) else {
                return EvalValue::Unknown(path.format_display());
            };
            resolve_grid_tail(grid, &path.segments[1..], path)
        }
        "owned" => {
            let Some(owned) = &snap.owned else {
                return EvalValue::Unknown("owned（本次快照没取到地块归属）".to_string());
            };
            if path.segments.len() != 1 {
                return EvalValue::Unknown(path.format_display());
            }
            let Some(gid) = path.segments[0].as_str() else {
                return EvalValue::Unknown(path.format_display());
            };
            EvalValue::Bool(owned.get(gid).copied().unwrap_or(false))
        }
        "seeds" => {
            let Some(seeds) = &snap.seeds else {
                return EvalValue::Unknown("seeds（本次快照没取到种子表）".to_string());
            };
            let Some(sp_id) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            let entry = seeds
                .get(sp_id)
                .cloned()
                .unwrap_or_else(SeedSnapshot::gone_default);
            resolve_json_segments(&Value::Object(entry.to_map()), &path.segments[1..], path)
        }
        "seedq" => {
            let Some(seedq) = &snap.seedq else {
                return EvalValue::Unknown("seedq（本次快照没取到种子表）".to_string());
            };
            if path.segments.len() == 1 {
                if let Some(k) = path.segments[0].as_str() {
                    if k.starts_with("spd_") {
                        let q = snap
                            .seeds
                            .as_ref()
                            .and_then(|sm| sm.get(k))
                            .map_or(0, |s| s.quantity);
                        return EvalValue::Int(q);
                    }
                    let up = k.to_ascii_uppercase();
                    let q = seedq
                        .get(k)
                        .or_else(|| seedq.get(&up))
                        .copied()
                        .unwrap_or(0);
                    return EvalValue::Int(q);
                }
            }
            resolve_counts_depth1(seedq, &path.segments, false, path)
        }
        "plots" => {
            let Some(plots) = &snap.plots else {
                return EvalValue::Unknown("plots（本次快照没取到农田表）".to_string());
            };
            let Some(pid) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            let entry = plots.get(pid).cloned().unwrap_or_else(|| {
                let mut d = Map::new();
                d.insert("status".into(), json!("NONE"));
                d
            });
            resolve_json_segments(&Value::Object(entry), &path.segments[1..], path)
        }
        "gridplot" => {
            let Some(gridplot) = &snap.gridplot else {
                return EvalValue::Unknown("gridplot（本次快照没取到农田表）".to_string());
            };
            let Some(gid) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            let entry = gridplot.get(gid).cloned().unwrap_or_else(|| {
                let mut d = Map::new();
                d.insert("status".into(), json!("EMPTY"));
                d
            });
            resolve_json_segments(&Value::Object(entry), &path.segments[1..], path)
        }
        "listing" => {
            let Some(listings) = &snap.listings else {
                return EvalValue::Unknown("listing（本次快照没取到挂单表）".to_string());
            };
            let Some(lid) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            let entry = listings
                .get(lid)
                .cloned()
                .unwrap_or_else(ListingSnapshot::gone_default);
            resolve_json_segments(&Value::Object(entry.to_map()), &path.segments[1..], path)
        }
        "merchant" => {
            let Some(merchants) = &snap.merchants else {
                return EvalValue::Unknown("merchant（本次快照没取到行商表）".to_string());
            };
            let Some(mid) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            let entry = merchants
                .get(mid)
                .cloned()
                .unwrap_or_else(MerchantSnapshot::gone_default);
            resolve_json_segments(&Value::Object(entry.to_map()), &path.segments[1..], path)
        }
        "subusers" => {
            let Some(subusers) = &snap.subusers else {
                return EvalValue::Unknown("subusers（本次快照没取到随从表）".to_string());
            };
            let Some(sid) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            let entry = subusers.get(sid).cloned().unwrap_or_else(|| {
                let mut d = Map::new();
                d.insert("status".into(), json!("GONE"));
                d.insert("exists".into(), json!(false));
                d.insert("level".into(), json!(0));
                d.insert("star".into(), json!(0));
                d
            });
            resolve_json_segments(&Value::Object(entry), &path.segments[1..], path)
        }
        "items" => {
            let Some(items) = &snap.items else {
                return EvalValue::Unknown("items（本次快照没取到装备道具表）".to_string());
            };
            let Some(iid) = path.segments.first().and_then(PathSeg::as_str) else {
                return EvalValue::Unknown(path.format_display());
            };
            if path.segments.len() == 1 {
                return match items.get(iid) {
                    Some(entry) => EvalValue::Json(Value::Object(entry.clone())),
                    None => EvalValue::Null,
                };
            }
            let entry = items.get(iid).cloned().unwrap_or_else(|| {
                let mut d = Map::new();
                d.insert("status".into(), json!("GONE"));
                d.insert("where".into(), json!("GONE"));
                d.insert("exists".into(), json!(false));
                d.insert("equipped".into(), json!(false));
                d.insert("durability".into(), json!(0));
                d
            });
            resolve_json_segments(&Value::Object(entry), &path.segments[1..], path)
        }
        "roads" => {
            let Some(roads) = &snap.adjacent_roads else {
                return EvalValue::Unknown("roads（本次快照没取到相邻道路路费）".to_string());
            };
            if path.segments.len() != 1 {
                return EvalValue::Unknown(path.format_display());
            }
            let Some(to_blk) = path.segments[0].as_str() else {
                return EvalValue::Unknown(path.format_display());
            };
            match roads.get(to_blk) {
                Some(&toll) => EvalValue::Int(toll),
                None => EvalValue::Null,
            }
        }
        custom_ns => {
            let Some(val) = snap.custom.get(custom_ns) else {
                return EvalValue::Unknown(format!("{custom_ns}（本次快照没取到这一块）"));
            };
            resolve_json_segments(val, &path.segments, path)
        }
    }
}

fn resolve_grid_tail(grid: &GridSnapshot, tail: &[PathSeg], full_path: &AttrPath) -> EvalValue {
    let Some(first) = tail.first().and_then(PathSeg::as_str) else {
        return if tail.is_empty() {
            EvalValue::Json(grid.to_json())
        } else {
            EvalValue::Unknown(full_path.format_display())
        };
    };

    // Storage-dependent fields MUST return `Unknown` when `storage_unknown == true`!
    let fl = first.to_ascii_lowercase();
    if matches!(
        fl.as_str(),
        "ore" | "wood" | "salt" | "fruit" | "goods" | "used"
    ) && grid.storage_unknown
    {
        return EvalValue::Unknown(format!("{}（库存未知）", full_path.format_display()));
    }

    match first {
        "ore" | "ORE" if tail.len() == 1 => EvalValue::Int(grid.ore),
        "wood" | "WOOD" if tail.len() == 1 => EvalValue::Int(grid.wood),
        "salt" | "SALT" if tail.len() == 1 => EvalValue::Int(grid.salt),
        "fruit" | "FRUIT" if tail.len() == 1 => EvalValue::Int(grid.fruit),
        "used" if tail.len() == 1 => match grid.used {
            Some(u) => EvalValue::Int(u),
            None => EvalValue::Null,
        },
        "goods" => resolve_counts_depth2(&grid.goods, &tail[1..], full_path),
        _ => resolve_json_segments(&grid.to_json(), tail, full_path),
    }
}

fn resolve_counts_depth1(
    map: &BTreeMap<String, i64>,
    segs: &[PathSeg],
    case_insensitive_keys: bool,
    full_path: &AttrPath,
) -> EvalValue {
    if segs.len() != 1 {
        return EvalValue::Unknown(full_path.format_display());
    }
    let Some(key) = segs[0].as_str() else {
        return EvalValue::Unknown(full_path.format_display());
    };
    if key.eq_ignore_ascii_case("ALL") {
        let total: i64 = map.values().sum();
        return EvalValue::Int(total);
    }
    if let Some(&v) = map.get(key) {
        return EvalValue::Int(v);
    }
    if case_insensitive_keys {
        let low = key.to_ascii_lowercase();
        if let Some(&v) = map.get(&low) {
            return EvalValue::Int(v);
        }
    }
    EvalValue::Int(0)
}

fn resolve_counts_depth2(
    map: &BTreeMap<String, BTreeMap<String, i64>>,
    segs: &[PathSeg],
    full_path: &AttrPath,
) -> EvalValue {
    match segs.len() {
        1 => {
            let Some(code) = segs[0].as_str() else {
                return EvalValue::Unknown(full_path.format_display());
            };
            if code == "ALL" {
                let total: i64 = map.values().flat_map(|sub| sub.values()).sum();
                return EvalValue::Int(total);
            }
            EvalValue::Unknown(full_path.format_display())
        }
        2 => {
            let (Some(code), Some(tier)) = (segs[0].as_str(), segs[1].as_str()) else {
                return EvalValue::Unknown(full_path.format_display());
            };
            let Some(sub) = map.get(code) else {
                return EvalValue::Int(0);
            };
            if tier == "ALL" {
                let total: i64 = sub.values().sum();
                return EvalValue::Int(total);
            }
            EvalValue::Int(sub.get(tier).copied().unwrap_or(0))
        }
        _ => EvalValue::Unknown(full_path.format_display()),
    }
}

fn resolve_json_segments(root_val: &Value, segs: &[PathSeg], full_path: &AttrPath) -> EvalValue {
    let mut cur = root_val;
    for seg in segs {
        match (cur, seg) {
            (Value::Object(m), PathSeg::Key(k)) => match m.get(k) {
                Some(next) => cur = next,
                None => return EvalValue::Unknown(full_path.format_display()),
            },
            (Value::Array(arr), PathSeg::Index(idx)) => {
                let resolved_idx = if *idx < 0 {
                    let pos = (arr.len() as i64) + *idx;
                    if pos < 0 {
                        return EvalValue::Unknown(full_path.format_display());
                    }
                    pos as usize
                } else {
                    *idx as usize
                };
                match arr.get(resolved_idx) {
                    Some(next) => cur = next,
                    None => return EvalValue::Unknown(full_path.format_display()),
                }
            }
            _ => return EvalValue::Unknown(full_path.format_display()),
        }
    }
    EvalValue::from_json(cur)
}
