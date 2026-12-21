//! Lexer and recursive-descent parser for UPF boolean/power-control expressions.

use super::BoolExpr;

pub(super) fn parse_expr(cleaned: &str) -> Result<BoolExpr, String> {
    let toks = tokenize(cleaned)?;
    if toks.is_empty() {
        return Err("empty UPF boolean expression".to_string());
    }
    let mut p = Parser {
        toks: &toks,
        pos: 0,
    };
    let expr = p.parse_or()?;
    if p.pos < p.toks.len() {
        return Err(format!(
            "unexpected token `{:?}` in UPF expression `{cleaned}`",
            p.toks[p.pos]
        ));
    }
    Ok(expr)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Lit(u64, u32),
    LParen,
    RParen,
    Bang,
    Tilde,
    AndAnd,
    OrOr,
    Amp,
    Pipe,
    Caret,
    EqEq,
    BangEq,
}

fn tokenize(s: &str) -> Result<Vec<Tok>, String> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i] as char;
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            '~' => {
                out.push(Tok::Tilde);
                i += 1;
            }
            '^' => {
                out.push(Tok::Caret);
                i += 1;
            }
            '!' => {
                if i + 1 < b.len() && b[i + 1] == b'=' {
                    out.push(Tok::BangEq);
                    i += 2;
                } else {
                    out.push(Tok::Bang);
                    i += 1;
                }
            }
            '&' => {
                if i + 1 < b.len() && b[i + 1] == b'&' {
                    out.push(Tok::AndAnd);
                    i += 2;
                } else {
                    out.push(Tok::Amp);
                    i += 1;
                }
            }
            '|' => {
                if i + 1 < b.len() && b[i + 1] == b'|' {
                    out.push(Tok::OrOr);
                    i += 2;
                } else {
                    out.push(Tok::Pipe);
                    i += 1;
                }
            }
            '=' => {
                if i + 1 < b.len() && b[i + 1] == b'=' {
                    out.push(Tok::EqEq);
                    i += 2;
                } else {
                    return Err(format!("unexpected `=` in `{s}`"));
                }
            }
            '0'..='9' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'\'' || b[i] == b'_')
                {
                    i += 1;
                }
                let raw = &s[start..i];
                let (val, width) = parse_sv_literal(raw)?;
                out.push(Tok::Lit(val, width));
            }
            _ if is_ident_start(c) => {
                let start = i;
                while i < b.len() && is_ident_cont(b[i] as char) {
                    i += 1;
                }
                out.push(Tok::Ident(s[start..i].to_string()));
            }
            _ => return Err(format!("unexpected character `{c}` in `{s}`")),
        }
    }
    Ok(out)
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '_' | '/' | '$' | '\\')
}

fn is_ident_cont(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.' | '[' | ']' | ':' | '$')
}

fn parse_sv_literal(raw: &str) -> Result<(u64, u32), String> {
    let clean = raw.replace('_', "");
    if let Some((w_str, rest)) = clean.split_once('\'') {
        let w: u32 = if w_str.is_empty() {
            1
        } else {
            w_str
                .parse()
                .map_err(|_| format!("invalid literal width `{raw}`"))?
        };
        let rest = rest.trim_start_matches(['s', 'S']);
        let (radix, digits) = match rest.as_bytes().first().copied() {
            Some(b'b' | b'B') => (2, &rest[1..]),
            Some(b'o' | b'O') => (8, &rest[1..]),
            Some(b'd' | b'D') => (10, &rest[1..]),
            Some(b'h' | b'H') => (16, &rest[1..]),
            _ => return Err(format!("invalid SV literal `{raw}`")),
        };
        let val = u64::from_str_radix(digits, radix)
            .map_err(|_| format!("invalid SV literal digits `{raw}`"))?;
        Ok((val, w.max(1)))
    } else {
        let val: u64 = clean
            .parse()
            .map_err(|_| format!("invalid integer literal `{raw}`"))?;
        let width = if val <= 1 {
            1
        } else {
            (64 - val.leading_zeros()).max(1)
        };
        Ok((val, width))
    }
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Tok> {
        self.toks.get(self.pos)
    }

    fn parse_or(&mut self) -> Result<BoolExpr, String> {
        let mut lhs = self.parse_xor()?;
        while matches!(self.peek(), Some(Tok::OrOr | Tok::Pipe)) {
            self.pos += 1;
            let rhs = self.parse_xor()?;
            lhs = BoolExpr::or(lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_xor(&mut self) -> Result<BoolExpr, String> {
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(Tok::Caret)) {
            self.pos += 1;
            let rhs = self.parse_and()?;
            lhs = BoolExpr::Xor(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<BoolExpr, String> {
        let mut lhs = self.parse_eq()?;
        while matches!(self.peek(), Some(Tok::AndAnd | Tok::Amp)) {
            self.pos += 1;
            let rhs = self.parse_eq()?;
            lhs = BoolExpr::and(lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_eq(&mut self) -> Result<BoolExpr, String> {
        let mut lhs = self.parse_unary()?;
        while let Some(op @ (Tok::EqEq | Tok::BangEq)) = self.peek() {
            let is_eq = matches!(op, Tok::EqEq);
            self.pos += 1;
            let rhs = self.parse_unary()?;
            lhs = if is_eq {
                BoolExpr::Eq(Box::new(lhs), Box::new(rhs))
            } else {
                BoolExpr::Neq(Box::new(lhs), Box::new(rhs))
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<BoolExpr, String> {
        match self.peek() {
            Some(Tok::Bang | Tok::Tilde) => {
                self.pos += 1;
                Ok(self.parse_unary()?.not())
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<BoolExpr, String> {
        match self.peek().cloned() {
            Some(Tok::LParen) => {
                self.pos += 1;
                let e = self.parse_or()?;
                if !matches!(self.peek(), Some(Tok::RParen)) {
                    return Err("unclosed `(` in UPF expression".to_string());
                }
                self.pos += 1;
                Ok(e)
            }
            Some(Tok::Ident(s)) => {
                self.pos += 1;
                if s.eq_ignore_ascii_case("true") {
                    Ok(BoolExpr::ConstBool(true))
                } else if s.eq_ignore_ascii_case("false") {
                    Ok(BoolExpr::ConstBool(false))
                } else {
                    Ok(BoolExpr::Sig(s))
                }
            }
            Some(Tok::Lit(v, w)) => {
                self.pos += 1;
                if w == 1 && (v == 0 || v == 1) {
                    Ok(BoolExpr::ConstBool(v == 1))
                } else {
                    Ok(BoolExpr::Lit { val: v, width: w })
                }
            }
            other => Err(format!("unexpected token `{other:?}` in UPF expression")),
        }
    }
}
