//! A parser for the small JavaScript subset Omasim's formation code is written in (see
//! the README): numbers, maths, `const`/`let`, `if`, `for`, `while`, ternaries, arrow
//! functions, constant arrays, and calls on `Math`, `color` and `target`. Anything outside
//! that subset is a parse error, and the formation can't be rendered natively.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Punct(&'static str),
}

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error(msg.into()))
}

// Longest first, so ">>>=" wins over ">>>" over ">>" over ">".
const PUNCTS: &[&str] = &[
    ">>>=", "===", "!==", ">>>", "**=", "<<=", ">>=", "...", "=>", "==", "!=", "<=", ">=", "&&",
    "||", "??", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "**", "<<", ">>", "+",
    "-", "*", "/", "%", "<", ">", "=", "!", "~", "&", "|", "^", "?", ":", ";", ",", ".", "(", ")",
    "[", "]", "{", "}",
];

pub fn lex(src: &str) -> Result<Vec<Tok>> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            match src[i + 2..].find("*/") {
                Some(e) => i += e + 4,
                None => return err("unterminated comment"),
            }
        } else if c.is_ascii_digit() || (c == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit())
        {
            let start = i;
            if b[i..].starts_with(b"0x") || b[i..].starts_with(b"0X") {
                i += 2;
                while i < b.len() && b[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let v = u64::from_str_radix(&src[start + 2..i], 16)
                    .map_err(|e| Error(e.to_string()))?;
                out.push(Tok::Num(v as f64));
                continue;
            }
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                i += 1;
            }
            if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
                i += 1;
                if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                    i += 1;
                }
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let v: f64 = src[start..i]
                .parse()
                .map_err(|_| Error(format!("bad number {}", &src[start..i])))?;
            out.push(Tok::Num(v));
        } else if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$') {
                i += 1;
            }
            out.push(Tok::Ident(src[start..i].to_string()));
        } else if c == b'"' || c == b'\'' || c == b'`' {
            let q = c;
            i += 1;
            let mut s = String::new();
            while i < b.len() && b[i] != q {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                }
                if q == b'`' && b[i] == b'$' && i + 1 < b.len() && b[i + 1] == b'{' {
                    return err("template literals with ${} aren't supported");
                }
                s.push(b[i] as char);
                i += 1;
            }
            if i >= b.len() {
                return err("unterminated string");
            }
            i += 1;
            out.push(Tok::Str(s));
        } else {
            match PUNCTS.iter().find(|p| b[i..].starts_with(p.as_bytes())) {
                Some(p) => {
                    out.push(Tok::Punct(p));
                    i += p.len();
                }
                None => return err(format!("unexpected character '{}'", c as char)),
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Num(f64),
    Str(String),
    Bool(bool),
    Ident(String),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Logical(&'static str, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Assign(&'static str, Box<Expr>, Box<Expr>),
    Update(&'static str, bool, Box<Expr>), // op, prefix, target
    Call(Box<Expr>, Vec<Expr>),
    New(Box<Expr>, Vec<Expr>),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Arrow(Vec<String>, Box<Stmt>), // body is a Block, or Return for an expression body
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Decl(bool, Vec<(String, Option<Expr>)>), // is_const
    Expr(Expr),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Box<Stmt>),
    While(Expr, Box<Stmt>),
    Block(Vec<Stmt>),
    Return(Option<Expr>),
    Break,
    Continue,
    Empty,
}

pub struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    /// How deeply statements and expressions are nested here (see MAX_DEPTH): a bracket
    /// with an operator before it is three levels (the operator, the expression inside
    /// the bracket and its operand), so real code, nested a dozen deep, is far inside it.
    depth: usize,
}

/// The deepest nesting of statements and expressions parsed. The parser, the translator
/// and naga all recurse on it, so a file nested thousands deep (a few kilobytes of
/// brackets) would overflow the stack and crash the daemon at every start.
pub const MAX_DEPTH: usize = 400;

pub fn parse(src: &str) -> Result<Vec<Stmt>> {
    let mut p = Parser {
        toks: lex(src)?,
        pos: 0,
        depth: 0,
    };
    let mut out = Vec::new();
    while p.pos < p.toks.len() {
        out.push(p.stmt()?);
    }
    Ok(out)
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }
    fn peek_at(&self, n: usize) -> Option<&Tok> {
        self.toks.get(self.pos + n)
    }
    fn is(&self, p: &str) -> bool {
        matches!(self.peek(), Some(Tok::Punct(q)) if *q == p)
    }
    fn is_kw(&self, k: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(q)) if q == k)
    }
    fn eat(&mut self, p: &str) -> bool {
        if self.is(p) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, p: &str) -> Result<()> {
        if self.eat(p) {
            Ok(())
        } else {
            err(format!("expected '{}' but found {:?}", p, self.peek()))
        }
    }
    fn ident(&mut self) -> Result<String> {
        match self.peek().cloned() {
            Some(Tok::Ident(s)) => {
                self.pos += 1;
                Ok(s)
            }
            t => err(format!("expected a name but found {:?}", t)),
        }
    }
    // Statements end at ';', or at a line break JavaScript would insert one at, which this
    // parser approximates by accepting a missing ';' before '}' or the end of input.
    fn semi(&mut self) {
        self.eat(";");
    }

    /// Runs `f` one level deeper, refusing past MAX_DEPTH.
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return err(format!("nested more than {} deep", MAX_DEPTH));
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// One level deeper for the rest of a chain (the caller puts `depth` back after it).
    fn deeper(&mut self) -> Result<()> {
        if self.depth >= MAX_DEPTH {
            return err(format!("nested more than {} deep", MAX_DEPTH));
        }
        self.depth += 1;
        Ok(())
    }

    fn stmt(&mut self) -> Result<Stmt> {
        self.nested(Self::stmt_inner)
    }

    fn stmt_inner(&mut self) -> Result<Stmt> {
        if self.eat(";") {
            return Ok(Stmt::Empty);
        }
        if self.eat("{") {
            let mut body = Vec::new();
            while !self.eat("}") {
                if self.peek().is_none() {
                    return err("unterminated block");
                }
                body.push(self.stmt()?);
            }
            return Ok(Stmt::Block(body));
        }
        if self.is_kw("const") || self.is_kw("let") || self.is_kw("var") {
            let s = self.decl()?;
            self.semi();
            return Ok(s);
        }
        if self.is_kw("function") {
            // function f(a, b) { ... }  ==  const f = (a, b) => { ... };
            self.pos += 1;
            let name = self.ident()?;
            let params = self.params()?;
            let body = self.stmt()?;
            return Ok(Stmt::Decl(
                true,
                vec![(name, Some(Expr::Arrow(params, Box::new(body))))],
            ));
        }
        if self.is_kw("if") {
            self.pos += 1;
            self.expect("(")?;
            let c = self.expr()?;
            self.expect(")")?;
            let t = self.stmt()?;
            let e = if self.is_kw("else") {
                self.pos += 1;
                Some(Box::new(self.stmt()?))
            } else {
                None
            };
            return Ok(Stmt::If(c, Box::new(t), e));
        }
        if self.is_kw("for") {
            self.pos += 1;
            self.expect("(")?;
            let init = if self.is(";") {
                None
            } else if self.is_kw("const") || self.is_kw("let") || self.is_kw("var") {
                Some(Box::new(self.decl()?))
            } else {
                Some(Box::new(Stmt::Expr(self.expr()?)))
            };
            if self.is_kw("of") || self.is_kw("in") {
                return err("for...of / for...in aren't supported");
            }
            self.expect(";")?;
            let cond = if self.is(";") {
                None
            } else {
                Some(self.expr()?)
            };
            self.expect(";")?;
            let step = if self.is(")") {
                None
            } else {
                Some(self.expr()?)
            };
            self.expect(")")?;
            let body = self.stmt()?;
            return Ok(Stmt::For(init, cond, step, Box::new(body)));
        }
        if self.is_kw("while") {
            self.pos += 1;
            self.expect("(")?;
            let c = self.expr()?;
            self.expect(")")?;
            return Ok(Stmt::While(c, Box::new(self.stmt()?)));
        }
        if self.is_kw("return") {
            self.pos += 1;
            let v = if self.is(";") || self.is("}") {
                None
            } else {
                Some(self.expr()?)
            };
            self.semi();
            return Ok(Stmt::Return(v));
        }
        if self.is_kw("break") {
            self.pos += 1;
            self.semi();
            return Ok(Stmt::Break);
        }
        if self.is_kw("continue") {
            self.pos += 1;
            self.semi();
            return Ok(Stmt::Continue);
        }
        for kw in [
            "class", "switch", "try", "throw", "do", "async", "await", "yield", "import", "with",
        ] {
            if self.is_kw(kw) {
                return err(format!("'{}' isn't supported", kw));
            }
        }
        let e = self.expr()?;
        self.semi();
        Ok(Stmt::Expr(e))
    }

    fn decl(&mut self) -> Result<Stmt> {
        let is_const = self.is_kw("const");
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            if self.is("[") || self.is("{") {
                return err("destructuring isn't supported");
            }
            let name = self.ident()?;
            let init = if self.eat("=") {
                Some(self.assign()?)
            } else {
                None
            };
            out.push((name, init));
            if !self.eat(",") {
                break;
            }
        }
        Ok(Stmt::Decl(is_const, out))
    }

    fn params(&mut self) -> Result<Vec<String>> {
        self.expect("(")?;
        let mut out = Vec::new();
        while !self.eat(")") {
            out.push(self.ident()?);
            // Far past any formation's, and each one is a pass over the function's text.
            if out.len() > 32 {
                return err("a function takes at most 32 parameters");
            }
            if self.is("=") {
                return err("default parameters aren't supported");
            }
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
        }
        Ok(out)
    }

    pub fn expr(&mut self) -> Result<Expr> {
        let e = self.assign()?;
        if self.is(",") {
            return err("the comma operator isn't supported");
        }
        Ok(e)
    }

    // Is the token stream at `(a, b) =>` or `a =>`?
    fn at_arrow(&self) -> bool {
        if let Some(Tok::Ident(_)) = self.peek() {
            return matches!(self.peek_at(1), Some(Tok::Punct("=>")));
        }
        if !self.is("(") {
            return false;
        }
        let mut n = 1;
        loop {
            match self.peek_at(n) {
                Some(Tok::Punct(")")) => {
                    return matches!(self.peek_at(n + 1), Some(Tok::Punct("=>")));
                }
                Some(Tok::Ident(_)) | Some(Tok::Punct(",")) => n += 1,
                _ => return false,
            }
        }
    }

    fn assign(&mut self) -> Result<Expr> {
        self.nested(Self::assign_inner)
    }

    fn assign_inner(&mut self) -> Result<Expr> {
        if self.at_arrow() {
            let params = if self.is("(") {
                self.params()?
            } else {
                vec![self.ident()?]
            };
            self.expect("=>")?;
            let body = if self.is("{") {
                self.stmt()?
            } else {
                Stmt::Return(Some(self.assign()?))
            };
            return Ok(Expr::Arrow(params, Box::new(body)));
        }
        let lhs = self.cond()?;
        for op in [
            "=", "+=", "-=", "*=", "/=", "%=", "**=", "|=", "&=", "^=", "<<=", ">>=", ">>>=",
        ] {
            if self.is(op) {
                self.pos += 1;
                if !matches!(lhs, Expr::Ident(_) | Expr::Index(..) | Expr::Member(..)) {
                    return err("invalid assignment target");
                }
                let rhs = self.assign()?;
                let op: &'static str = PUNCTS.iter().find(|p| **p == op).unwrap();
                return Ok(Expr::Assign(op, Box::new(lhs), Box::new(rhs)));
            }
        }
        Ok(lhs)
    }

    fn cond(&mut self) -> Result<Expr> {
        let c = self.binary(0)?;
        if self.eat("?") {
            let t = self.assign()?;
            self.expect(":")?;
            let e = self.assign()?;
            return Ok(Expr::Cond(Box::new(c), Box::new(t), Box::new(e)));
        }
        Ok(c)
    }

    fn binary(&mut self, min_prec: u8) -> Result<Expr> {
        let lhs = self.unary()?;
        // Each operator in a chain (a + b + c ...) nests the tree a level deeper, so the
        // chain counts towards MAX_DEPTH too.
        let outer = self.depth;
        let r = self.binary_chain(lhs, min_prec);
        self.depth = outer;
        r
    }

    fn binary_chain(&mut self, mut lhs: Expr, min_prec: u8) -> Result<Expr> {
        loop {
            let (op, prec) = match self.peek() {
                Some(Tok::Punct(p)) => match binary_prec(p) {
                    Some(pr) => (*p, pr),
                    None => break,
                },
                Some(Tok::Ident(k)) if k == "instanceof" || k == "in" => {
                    return err(format!("'{}' isn't supported", k));
                }
                _ => break,
            };
            if prec < min_prec {
                break;
            }
            self.pos += 1;
            self.deeper()?;
            // ** is right-associative; everything else is left-associative.
            let rhs = if op == "**" {
                self.binary(prec)?
            } else {
                self.binary(prec + 1)?
            };
            lhs = if op == "&&" || op == "||" || op == "??" {
                Expr::Logical(op, Box::new(lhs), Box::new(rhs))
            } else {
                Expr::Binary(op, Box::new(lhs), Box::new(rhs))
            };
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr> {
        self.nested(Self::unary_inner)
    }

    fn unary_inner(&mut self) -> Result<Expr> {
        for op in ["-", "+", "!", "~"] {
            if self.is(op) {
                self.pos += 1;
                let e = self.unary()?;
                let op: &'static str = PUNCTS.iter().find(|p| **p == op).unwrap();
                return Ok(Expr::Unary(op, Box::new(e)));
            }
        }
        for op in ["++", "--"] {
            if self.is(op) {
                self.pos += 1;
                let e = self.unary()?;
                let op: &'static str = PUNCTS.iter().find(|p| **p == op).unwrap();
                return Ok(Expr::Update(op, true, Box::new(e)));
            }
        }
        if self.is_kw("typeof") || self.is_kw("delete") || self.is_kw("void") {
            return err("typeof/delete/void aren't supported");
        }
        let e = self.postfix()?;
        for op in ["++", "--"] {
            if self.is(op) {
                self.pos += 1;
                let op: &'static str = PUNCTS.iter().find(|p| **p == op).unwrap();
                return Ok(Expr::Update(op, false, Box::new(e)));
            }
        }
        Ok(e)
    }

    fn args(&mut self) -> Result<Vec<Expr>> {
        let mut out = Vec::new();
        while !self.eat(")") {
            if self.is("...") {
                return err("spread isn't supported");
            }
            out.push(self.assign()?);
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
        }
        Ok(out)
    }

    fn postfix(&mut self) -> Result<Expr> {
        // Like an operator chain, each .x, (...) or [...] nests the tree a level deeper.
        let outer = self.depth;
        let r = self.postfix_chain();
        self.depth = outer;
        r
    }

    fn postfix_chain(&mut self) -> Result<Expr> {
        let mut e = if self.is_kw("new") {
            self.pos += 1;
            let mut callee = Expr::Ident(self.ident()?);
            while self.eat(".") {
                self.deeper()?;
                callee = Expr::Member(Box::new(callee), self.ident()?);
            }
            let args = if self.eat("(") { self.args()? } else { vec![] };
            Expr::New(Box::new(callee), args)
        } else {
            self.primary()?
        };
        loop {
            if self.is(".") || self.is("(") || self.is("[") {
                self.deeper()?;
            }
            if self.eat(".") {
                e = Expr::Member(Box::new(e), self.ident()?);
            } else if self.eat("(") {
                e = Expr::Call(Box::new(e), self.args()?);
            } else if self.eat("[") {
                let i = self.expr()?;
                self.expect("]")?;
                e = Expr::Index(Box::new(e), Box::new(i));
            } else if self.is("?") && matches!(self.peek_at(1), Some(Tok::Punct("."))) {
                return err("optional chaining isn't supported");
            } else {
                return Ok(e);
            }
        }
    }

    fn primary(&mut self) -> Result<Expr> {
        match self.peek().cloned() {
            Some(Tok::Num(v)) => {
                self.pos += 1;
                Ok(Expr::Num(v))
            }
            Some(Tok::Str(s)) => {
                self.pos += 1;
                Ok(Expr::Str(s))
            }
            Some(Tok::Ident(s)) => {
                self.pos += 1;
                Ok(match s.as_str() {
                    "true" => Expr::Bool(true),
                    "false" => Expr::Bool(false),
                    _ => Expr::Ident(s),
                })
            }
            Some(Tok::Punct("(")) => {
                self.pos += 1;
                let e = self.expr()?;
                self.expect(")")?;
                Ok(e)
            }
            Some(Tok::Punct("[")) => {
                self.pos += 1;
                let mut items = Vec::new();
                while !self.eat("]") {
                    items.push(self.assign()?);
                    if !self.eat(",") {
                        self.expect("]")?;
                        break;
                    }
                }
                Ok(Expr::Array(items))
            }
            Some(Tok::Punct("{")) => {
                self.pos += 1;
                let mut fields = Vec::new();
                while !self.eat("}") {
                    let key = match self.peek().cloned() {
                        Some(Tok::Ident(s)) | Some(Tok::Str(s)) => s,
                        t => return err(format!("expected an object key but found {:?}", t)),
                    };
                    self.pos += 1;
                    self.expect(":")?;
                    fields.push((key, self.assign()?));
                    if !self.eat(",") {
                        self.expect("}")?;
                        break;
                    }
                }
                Ok(Expr::Object(fields))
            }
            t => err(format!("unexpected {:?}", t)),
        }
    }
}

fn binary_prec(p: &str) -> Option<u8> {
    Some(match p {
        "??" => 1,
        "||" => 2,
        "&&" => 3,
        "|" => 4,
        "^" => 5,
        "&" => 6,
        "==" | "!=" | "===" | "!==" => 7,
        "<" | ">" | "<=" | ">=" => 8,
        "<<" | ">>" | ">>>" => 9,
        "+" | "-" => 10,
        "*" | "/" | "%" => 11,
        "**" => 12,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence() {
        let s = parse("const a = 1 + 2 * 3 ** 2;").unwrap();
        let Stmt::Decl(true, d) = &s[0] else { panic!() };
        let Some(Expr::Binary("+", _, r)) = &d[0].1 else {
            panic!("{:?}", d)
        };
        assert!(matches!(**r, Expr::Binary("*", _, _)));
    }

    #[test]
    fn arrows_and_functions() {
        let s = parse("const rnd = (n) => { const x = Math.sin(n); return x - Math.floor(x); }; const g = n => rnd(n) * 2; function h(a, b) { return a + b }").unwrap();
        assert_eq!(s.len(), 3);
        assert!(matches!(&s[1], Stmt::Decl(true, d) if matches!(d[0].1, Some(Expr::Arrow(..)))));
    }

    #[test]
    fn hex_and_unsigned_shift() {
        let s = parse("color.setHex(0x00ff88); const h = ((i * 2654435761) >>> 0) / 4294967296;")
            .unwrap();
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn rejects_unsupported() {
        assert!(parse("class A {}").is_err());
        assert!(parse("const [a, b] = c;").is_err());
    }
}
