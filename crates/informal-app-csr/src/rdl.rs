//! Native SystemRDL 2.0 (`.rdl`) parser feeding `informal-app-csr`'s canonical
//! [`CsrRegSpec`] / [`CsrFieldSpec`] register model (`RDL-01`).

use crate::csr::{CsrFieldSpec, CsrRegSpec};
use informal_svlang::ral::parse_sv_u64;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Num(String),
    Str(String),
    Sym(char),
    PlusEq,
    Range, // `:`
}

fn tokenize(input: &str) -> Result<Vec<Tok>, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `//` or `#`
        if b == b'#' || (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Quoted string
        if b == b'"' {
            i += 1;
            let mut s = String::new();
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                }
                s.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push(Tok::Str(s));
            continue;
        }
        if b == b'+' && i + 1 < bytes.len() && bytes[i + 1] == b'=' {
            out.push(Tok::PlusEq);
            i += 2;
            continue;
        }
        if b == b':' {
            out.push(Tok::Range);
            i += 1;
            continue;
        }
        if matches!(
            b,
            b'{' | b'}'
                | b'['
                | b']'
                | b'('
                | b')'
                | b';'
                | b'='
                | b'@'
                | b','
                | b'.'
                | b'%'
                | b'-'
        ) {
            out.push(Tok::Sym(b as char));
            i += 1;
            continue;
        }
        // Number (decimal, 0x..., or SV-style 8'hFF / 'hFF)
        if b.is_ascii_digit()
            || (b == b'\''
                && i + 1 < bytes.len()
                && matches!(
                    bytes[i + 1].to_ascii_lowercase(),
                    b'h' | b'd' | b'b' | b'o' | b'0' | b'1'
                ))
        {
            let start = i;
            while i < bytes.len() {
                let c = bytes[i];
                if c.is_ascii_alphanumeric() || c == b'_' || c == b'\'' {
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Tok::Num(input[start..i].to_string()));
            continue;
        }
        // Identifier
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(input[start..i].to_string()));
            continue;
        }
        return Err(format!("SystemRDL: unexpected character `{}`", b as char));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct Defaults {
    regwidth: u32,
    sw: String,
    hw: String,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            regwidth: 32,
            sw: "rw".to_string(),
            hw: "r".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct RegTemplate {
    reg_width: u32,
    regwen: Option<String>,
    fields: Vec<CsrFieldSpec>,
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
    reg_types: HashMap<String, RegTemplate>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Tok> {
        self.toks.get(self.pos)
    }

    fn peek_n(&self, n: usize) -> Option<&'a Tok> {
        self.toks.get(self.pos + n)
    }

    fn next(&mut self) -> Option<&'a Tok> {
        let t = self.toks.get(self.pos)?;
        self.pos += 1;
        Some(t)
    }

    fn eat_sym(&mut self, ch: char) -> bool {
        if matches!(self.peek(), Some(Tok::Sym(c)) if *c == ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, ch: char) -> Result<(), String> {
        if self.eat_sym(ch) {
            Ok(())
        } else {
            Err(format!(
                "SystemRDL: expected `{ch}`, got `{:?}`",
                self.peek()
            ))
        }
    }

    fn parse_u64(&mut self) -> Result<u64, String> {
        match self.next() {
            Some(Tok::Num(s)) => {
                parse_sv_u64(s).ok_or_else(|| format!("SystemRDL: invalid integer literal `{s}`"))
            }
            other => Err(format!(
                "SystemRDL: expected integer literal, got `{other:?}`"
            )),
        }
    }

    fn parse_ident(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Ident(s)) => Ok(s.clone()),
            other => Err(format!("SystemRDL: expected identifier, got `{other:?}`")),
        }
    }

    fn skip_until_semi(&mut self) {
        let mut depth = 0usize;
        while let Some(t) = self.next() {
            match t {
                Tok::Sym('{') => depth += 1,
                Tok::Sym('}') => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                Tok::Sym(';') if depth == 0 => break,
                _ => {}
            }
        }
    }

    fn parse_top(&mut self) -> Result<Vec<CsrRegSpec>, String> {
        let mut out = Vec::new();
        let mut defaults = Defaults::default();
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Ident(kw) if kw == "addrmap" || kw == "regfile" => {
                    self.next();
                    // Optional type name before `{`
                    if matches!(self.peek(), Some(Tok::Ident(_))) {
                        self.next();
                    }
                    self.expect_sym('{')?;
                    let regs = self.parse_container_body(0, &mut defaults)?;
                    self.expect_sym('}')?;
                    // Optional instance name / offset before `;`
                    let mut base_off = 0u64;
                    if matches!(self.peek(), Some(Tok::Ident(_))) {
                        self.next();
                    }
                    if self.eat_sym('@') {
                        base_off = self.parse_u64()?;
                    }
                    let _ = self.eat_sym(';');
                    for mut r in regs {
                        r.offset += base_off;
                        out.push(r);
                    }
                }
                Tok::Ident(kw) if kw == "reg" => {
                    let mut cur_off = 0u64;
                    let regs = self.parse_reg_stmt(&mut cur_off, &defaults)?;
                    out.extend(regs);
                }
                Tok::Ident(kw) if kw == "property" || kw == "enum" || kw == "signal" => {
                    self.skip_until_semi();
                }
                _ => {
                    self.next();
                }
            }
        }
        Ok(out)
    }

    fn parse_container_body(
        &mut self,
        base_offset: u64,
        parent_defaults: &mut Defaults,
    ) -> Result<Vec<CsrRegSpec>, String> {
        let mut defaults = parent_defaults.clone();
        let mut regs = Vec::new();
        let mut cur_offset = base_offset;

        while let Some(tok) = self.peek() {
            if matches!(tok, Tok::Sym('}')) {
                break;
            }
            match tok {
                Tok::Ident(kw) if kw == "default" => {
                    self.next();
                    let prop = self.parse_ident()?;
                    if self.eat_sym('=') {
                        match prop.as_str() {
                            "regwidth" => defaults.regwidth = self.parse_u64()? as u32,
                            "sw" => defaults.sw = self.parse_ident()?.to_ascii_lowercase(),
                            "hw" => defaults.hw = self.parse_ident()?.to_ascii_lowercase(),
                            _ => self.skip_until_semi(),
                        }
                    }
                    let _ = self.eat_sym(';');
                }
                Tok::Ident(kw) if kw == "regwidth" => {
                    self.next();
                    if self.eat_sym('=') {
                        defaults.regwidth = self.parse_u64()? as u32;
                    }
                    let _ = self.eat_sym(';');
                }
                Tok::Ident(kw) if kw == "reg" => {
                    let parsed = self.parse_reg_stmt(&mut cur_offset, &defaults)?;
                    regs.extend(parsed);
                }
                Tok::Ident(kw) if kw == "regfile" || kw == "addrmap" => {
                    self.next();
                    if matches!(self.peek(), Some(Tok::Ident(_))) {
                        self.next();
                    }
                    self.expect_sym('{')?;
                    let sub_regs = self.parse_container_body(0, &mut defaults)?;
                    self.expect_sym('}')?;
                    let prefix = if matches!(self.peek(), Some(Tok::Ident(_))) {
                        Some(self.parse_ident()?)
                    } else {
                        None
                    };
                    let mut sub_off = cur_offset;
                    if self.eat_sym('@') {
                        sub_off = base_offset + self.parse_u64()?;
                    }
                    let _ = self.eat_sym(';');
                    let mut max_end = sub_off;
                    for mut r in sub_regs {
                        r.offset += sub_off;
                        if let Some(ref p) = prefix {
                            r.name = format!("{p}_{}", r.name);
                        }
                        let step = u64::from((r.reg_width / 8).max(1));
                        max_end = max_end.max(r.offset + step);
                        regs.push(r);
                    }
                    cur_offset = max_end;
                }
                Tok::Ident(type_name) if self.reg_types.contains_key(type_name) => {
                    let tmpl = self.reg_types.get(type_name).unwrap().clone();
                    self.next();
                    let insts = self.parse_reg_instances(&tmpl, &mut cur_offset)?;
                    regs.extend(insts);
                }
                _ => {
                    self.skip_until_semi();
                }
            }
        }
        Ok(regs)
    }

    fn parse_reg_stmt(
        &mut self,
        cur_offset: &mut u64,
        defaults: &Defaults,
    ) -> Result<Vec<CsrRegSpec>, String> {
        let _ = self.next(); // `reg`
        let type_name = if matches!(self.peek(), Some(Tok::Ident(_)))
            && matches!(self.peek_n(1), Some(Tok::Sym('{')))
        {
            Some(self.parse_ident()?)
        } else {
            None
        };
        self.expect_sym('{')?;
        let tmpl = self.parse_reg_body(defaults)?;
        self.expect_sym('}')?;

        if let Some(ref tn) = type_name {
            self.reg_types.insert(tn.clone(), tmpl.clone());
        }

        // Pure type definition: `reg foo_t { ... };`
        if self.eat_sym(';') {
            return Ok(Vec::new());
        }
        self.parse_reg_instances(&tmpl, cur_offset)
    }

    fn parse_reg_instances(
        &mut self,
        tmpl: &RegTemplate,
        cur_offset: &mut u64,
    ) -> Result<Vec<CsrRegSpec>, String> {
        let mut out = Vec::new();
        let default_stride = u64::from((tmpl.reg_width / 8).max(1));
        loop {
            let name = self.parse_ident()?;
            let mut count = 1u64;
            if self.eat_sym('[') {
                count = self.parse_u64()?;
                self.expect_sym(']')?;
            }
            let mut offset = *cur_offset;
            let mut stride = default_stride;
            loop {
                if self.eat_sym('@') {
                    offset = self.parse_u64()?;
                } else if matches!(self.peek(), Some(Tok::PlusEq)) {
                    self.next();
                    stride = self.parse_u64()?;
                } else if self.eat_sym('%') {
                    let align = self.parse_u64()?.max(1);
                    offset = offset.div_ceil(align) * align;
                } else {
                    break;
                }
            }
            if count == 1 {
                out.push(CsrRegSpec {
                    name,
                    offset,
                    reg_width: tmpl.reg_width,
                    regwen: tmpl.regwen.clone(),
                    fields: tmpl.fields.clone(),
                });
                *cur_offset = offset + default_stride;
            } else {
                for idx in 0..count {
                    out.push(CsrRegSpec {
                        name: format!("{name}_{idx}"),
                        offset: offset + idx * stride,
                        reg_width: tmpl.reg_width,
                        regwen: tmpl.regwen.clone(),
                        fields: tmpl.fields.clone(),
                    });
                }
                *cur_offset = offset + count * stride;
            }
            if !self.eat_sym(',') {
                break;
            }
        }
        let _ = self.eat_sym(';');
        Ok(out)
    }

    fn parse_reg_body(&mut self, defaults: &Defaults) -> Result<RegTemplate, String> {
        let mut reg_width = defaults.regwidth;
        let mut reg_defaults = defaults.clone();
        let mut regwen: Option<String> = None;
        let mut fields = Vec::new();
        let mut next_lsb = 0u32;

        while let Some(tok) = self.peek() {
            if matches!(tok, Tok::Sym('}')) {
                break;
            }
            match tok {
                Tok::Ident(kw) if kw == "default" => {
                    self.next();
                    let prop = self.parse_ident()?;
                    if self.eat_sym('=') {
                        match prop.as_str() {
                            "sw" => reg_defaults.sw = self.parse_ident()?.to_ascii_lowercase(),
                            "hw" => reg_defaults.hw = self.parse_ident()?.to_ascii_lowercase(),
                            "regwidth" => {
                                reg_width = self.parse_u64()? as u32;
                                reg_defaults.regwidth = reg_width;
                            }
                            _ => self.skip_until_semi(),
                        }
                    }
                    let _ = self.eat_sym(';');
                }
                Tok::Ident(kw) if kw == "regwidth" => {
                    self.next();
                    if self.eat_sym('=') {
                        reg_width = self.parse_u64()? as u32;
                    }
                    let _ = self.eat_sym(';');
                }
                Tok::Ident(kw) if kw == "regwen" => {
                    self.next();
                    if self.eat_sym('=') {
                        regwen = match self.next() {
                            Some(Tok::Str(s)) | Some(Tok::Ident(s)) => Some(s.clone()),
                            _ => None,
                        };
                    }
                    let _ = self.eat_sym(';');
                }
                Tok::Ident(kw) if kw == "field" => {
                    let (mut fld, fld_regwen) = self.parse_field_stmt(&reg_defaults, next_lsb)?;
                    if regwen.is_none() {
                        regwen = fld_regwen;
                    }
                    next_lsb = (fld.lsb + fld.width).max(next_lsb);
                    if fld.lsb + fld.width > reg_width {
                        fld.width = reg_width.saturating_sub(fld.lsb).max(1);
                    }
                    fields.push(fld);
                }
                _ => {
                    self.skip_until_semi();
                }
            }
        }
        Ok(RegTemplate {
            reg_width,
            regwen,
            fields,
        })
    }

    fn parse_field_stmt(
        &mut self,
        defaults: &Defaults,
        default_lsb: u32,
    ) -> Result<(CsrFieldSpec, Option<String>), String> {
        let _ = self.next(); // `field`
        if matches!(self.peek(), Some(Tok::Ident(_)))
            && matches!(self.peek_n(1), Some(Tok::Sym('{')))
        {
            self.next();
        }
        self.expect_sym('{')?;

        let mut sw = defaults.sw.clone();
        let mut onwrite: Option<String> = None;
        let mut onread: Option<String> = None;
        let mut reset: Option<u64> = None;
        let mut volatile = false;
        let mut field_regwen: Option<String> = None;

        while let Some(tok) = self.peek() {
            if matches!(tok, Tok::Sym('}')) {
                break;
            }
            let prop = match self.next() {
                Some(Tok::Ident(s)) => s.to_ascii_lowercase(),
                _ => {
                    self.skip_until_semi();
                    continue;
                }
            };
            match prop.as_str() {
                "sw" => {
                    if self.eat_sym('=') {
                        sw = self.parse_ident()?.to_ascii_lowercase();
                    }
                    let _ = self.eat_sym(';');
                }
                "hw" => {
                    if self.eat_sym('=') {
                        let hw = self.parse_ident()?.to_ascii_lowercase();
                        if hw == "w" || hw == "rw" {
                            // Hardware can write to field only when explicitly marked volatile;
                            // keep default false unless `volatile` / `donttest` set.
                        }
                    }
                    let _ = self.eat_sym(';');
                }
                "onwrite" => {
                    if self.eat_sym('=') {
                        onwrite = Some(self.parse_ident()?.to_ascii_lowercase());
                    }
                    let _ = self.eat_sym(';');
                }
                "onread" => {
                    if self.eat_sym('=') {
                        onread = Some(self.parse_ident()?.to_ascii_lowercase());
                    }
                    let _ = self.eat_sym(';');
                }
                "woclr" => {
                    let en = if self.eat_sym('=') {
                        !matches!(self.next(), Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("false"))
                    } else {
                        true
                    };
                    if en {
                        onwrite = Some("woclr".to_string());
                    }
                    let _ = self.eat_sym(';');
                }
                "woset" => {
                    let en = if self.eat_sym('=') {
                        !matches!(self.next(), Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("false"))
                    } else {
                        true
                    };
                    if en {
                        onwrite = Some("woset".to_string());
                    }
                    let _ = self.eat_sym(';');
                }
                "wzc" => {
                    let en = if self.eat_sym('=') {
                        !matches!(self.next(), Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("false"))
                    } else {
                        true
                    };
                    if en {
                        onwrite = Some("wzc".to_string());
                    }
                    let _ = self.eat_sym(';');
                }
                "rclr" => {
                    let en = if self.eat_sym('=') {
                        !matches!(self.next(), Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("false"))
                    } else {
                        true
                    };
                    if en {
                        onread = Some("rclr".to_string());
                    }
                    let _ = self.eat_sym(';');
                }
                "reset" => {
                    if self.eat_sym('=') {
                        reset = Some(self.parse_u64()?);
                    }
                    let _ = self.eat_sym(';');
                }
                "swwe" => {
                    if self.eat_sym('=') {
                        // `swwe = CFG_REGWEN.wen;` or `swwe = CFG_REGWEN;`
                        if let Some(Tok::Ident(first)) = self.next() {
                            if !first.eq_ignore_ascii_case("true")
                                && !first.eq_ignore_ascii_case("false")
                            {
                                field_regwen = Some(first.clone());
                            }
                            while self.eat_sym('.') {
                                let _ = self.next();
                            }
                        }
                    }
                    let _ = self.eat_sym(';');
                }
                "volatile" | "donttest" => {
                    volatile = if self.eat_sym('=') {
                        !matches!(self.next(), Some(Tok::Ident(s)) if s.eq_ignore_ascii_case("false"))
                    } else {
                        true
                    };
                    let _ = self.eat_sym(';');
                }
                _ => {
                    self.skip_until_semi();
                }
            }
        }
        self.expect_sym('}')?;

        let name = self.parse_ident()?;
        let (mut lsb, mut width) = (default_lsb, 1u32);
        if self.eat_sym('[') {
            let first = self.parse_u64()? as u32;
            if matches!(self.peek(), Some(Tok::Range)) {
                self.next();
                let second = self.parse_u64()? as u32;
                let (hi, lo) = if first >= second {
                    (first, second)
                } else {
                    (second, first)
                };
                lsb = lo;
                width = hi - lo + 1;
            } else {
                // SystemRDL `[N]` means N-bit wide field starting at `default_lsb`
                // (or 1-bit at `first` if followed by nothing — SystemRDL 2.0 §10.4 defines `[width]`).
                lsb = default_lsb;
                width = first.max(1);
            }
            self.expect_sym(']')?;
        }
        if self.eat_sym('=') {
            reset = Some(self.parse_u64()?);
        }
        let _ = self.eat_sym(';');

        let access = map_rdl_access(&sw, onwrite.as_deref(), onread.as_deref());
        Ok((
            CsrFieldSpec {
                name,
                lsb,
                width,
                access,
                reset: reset.unwrap_or(0),
                has_reset: reset.is_some(),
                volatile,
                rtl_path: None,
            },
            field_regwen,
        ))
    }
}

fn map_rdl_access(sw: &str, onwrite: Option<&str>, onread: Option<&str>) -> String {
    if let Some(ow) = onwrite {
        match ow {
            "woclr" => return "RW1C".to_string(),
            "woset" => return "RW1S".to_string(),
            "wzc" => return "RW0C".to_string(),
            _ => {}
        }
    }
    if let Some(or) = onread {
        if or == "rclr" {
            return "RC".to_string();
        }
    }
    match sw {
        "r" => "RO".to_string(),
        "w" => "WO".to_string(),
        _ => "RW".to_string(),
    }
}

/// Parses a SystemRDL 2.0 (`.rdl`) specification into canonical [`CsrRegSpec`] entries.
pub fn parse_rdl_csr(text: &str) -> Result<Vec<CsrRegSpec>, String> {
    let toks = tokenize(text)?;
    let mut parser = Parser {
        toks: &toks,
        pos: 0,
        reg_types: HashMap::new(),
    };
    let regs = parser.parse_top()?;
    if regs.is_empty() {
        return Err("SystemRDL: no `reg` definitions found in specification".to_string());
    }
    Ok(regs)
}
