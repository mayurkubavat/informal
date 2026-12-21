//! CSR specification parsers for OpenTitan HJSON/JSON, CSV, and UVM RAL `.sv` files.

use super::{CsrFieldSpec, CsrRegSpec};
use informal_svlang::ral::{extract_ral_from_files, parse_sv_u64};
use std::collections::HashMap;
use std::path::Path;

/// Converts OpenTitan-style HJSON text (`//` & `#` & `/* */` comments, unquoted
/// keys, unquoted identifier/hex values, trailing commas) into strict JSON.
pub fn normalize_hjson_to_json(input: &str) -> String {
    // Pass 1: strip `//`, `#`, and `/* ... */` comments outside quoted strings.
    let bytes = input.as_bytes();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            no_comments.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                no_comments.push(bytes[i] as char);
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            no_comments.push('"');
            i += 1;
        } else if b == b'#' || (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            no_comments.push(b as char);
            i += 1;
        }
    }

    // Pass 2: quote unquoted keys & bareword values, insert missing commas at newlines,
    // and strip trailing commas before `}` or `]`.
    #[derive(Clone, Debug)]
    enum Tok {
        Sym(char),
        Str(String),
        Raw(String),
        Newline,
    }
    let cb = no_comments.as_bytes();
    let mut toks: Vec<Tok> = Vec::new();
    let mut j = 0;
    while j < cb.len() {
        let ch = cb[j] as char;
        if ch == '\n' {
            toks.push(Tok::Newline);
            j += 1;
        } else if ch.is_ascii_whitespace() {
            j += 1;
        } else if matches!(ch, '{' | '}' | '[' | ']' | ':' | ',') {
            toks.push(Tok::Sym(ch));
            j += 1;
        } else if ch == '"' || ch == '\'' {
            let quote = ch;
            j += 1;
            let mut s = String::new();
            while j < cb.len() && cb[j] as char != quote {
                if cb[j] == b'\\' && j + 1 < cb.len() {
                    j += 1;
                    s.push(cb[j] as char);
                } else {
                    s.push(cb[j] as char);
                }
                j += 1;
            }
            if j < cb.len() {
                j += 1;
            }
            toks.push(Tok::Str(s));
        } else {
            let start = j;
            while j < cb.len() {
                let c = cb[j] as char;
                if c.is_ascii_whitespace() || matches!(c, '{' | '}' | '[' | ']' | ':' | ',') {
                    break;
                }
                j += 1;
            }
            toks.push(Tok::Raw(no_comments[start..j].to_string()));
        }
    }

    // Materialize JSON tokens (without newlines, adding implied commas between value and next key/elem).
    let mut clean: Vec<String> = Vec::new();
    let next_non_nl =
        |from: usize| -> Option<&Tok> { toks[from..].iter().find(|t| !matches!(t, Tok::Newline)) };
    let mut saw_nl = false;
    for (idx, tok) in toks.iter().enumerate() {
        match tok {
            Tok::Newline => {
                saw_nl = true;
            }
            other => {
                if saw_nl {
                    let prev_ends_val = clean.last().is_some_and(|p| {
                        p == "}"
                            || p == "]"
                            || p.starts_with('"')
                            || p.chars()
                                .next()
                                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '-')
                    });
                    let next_starts_item = !matches!(other, Tok::Sym('}' | ']' | ',' | ':'));
                    if prev_ends_val && next_starts_item {
                        clean.push(",".into());
                    }
                    saw_nl = false;
                }
                match other {
                    Tok::Sym(c) => {
                        if matches!(c, '}' | ']') && clean.last().map(String::as_str) == Some(",") {
                            clean.pop();
                        }
                        clean.push(c.to_string());
                    }
                    Tok::Str(s) => {
                        clean.push(serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")));
                    }
                    Tok::Raw(r) => {
                        let is_key = matches!(next_non_nl(idx + 1), Some(Tok::Sym(':')));
                        let is_json_lit = !is_key
                            && (r == "true"
                                || r == "false"
                                || r == "null"
                                || r.parse::<i64>().is_ok()
                                || r.parse::<f64>().is_ok());
                        if is_json_lit {
                            clean.push(r.clone());
                        } else {
                            clean.push(
                                serde_json::to_string(r).unwrap_or_else(|_| format!("\"{r}\"")),
                            );
                        }
                    }
                    Tok::Newline => unreachable!(),
                }
            }
        }
    }
    // Final sweep removing any `, }` or `, ]`.
    let mut out = String::new();
    for idx in 0..clean.len() {
        if clean[idx] == "," && matches!(clean.get(idx + 1).map(String::as_str), Some("}" | "]")) {
            continue;
        }
        out.push_str(&clean[idx]);
        if matches!(clean[idx].as_str(), ":" | ",") {
            out.push(' ');
        }
    }
    out
}

fn parse_bit_range(spec: &str) -> Result<(u32, u32), String> {
    let s = spec.trim().trim_matches(['[', ']']);
    if let Some((hi_s, lo_s)) = s.split_once(':') {
        let hi: u32 = hi_s
            .trim()
            .parse()
            .map_err(|_| format!("bad bit range `{spec}`"))?;
        let lo: u32 = lo_s
            .trim()
            .parse()
            .map_err(|_| format!("bad bit range `{spec}`"))?;
        if hi < lo {
            return Err(format!(
                "descending bit range [hi:lo] expected, got `{spec}`"
            ));
        }
        Ok((lo, hi - lo + 1))
    } else {
        let bit: u32 = s.parse().map_err(|_| format!("bad bit index `{spec}`"))?;
        Ok((bit, 1))
    }
}

fn json_u64(v: &serde_json::Value) -> Option<u64> {
    match v {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::Bool(b) => Some(u64::from(*b)),
        serde_json::Value::String(s) => parse_sv_u64(s),
        _ => None,
    }
}

fn json_bool(v: &serde_json::Value) -> Option<bool> {
    match v {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        serde_json::Value::Number(n) => n.as_u64().map(|x| x != 0),
        _ => None,
    }
}

/// Parses an OpenTitan HJSON/JSON CSR specification into [`CsrRegSpec`] entries.
pub fn parse_hjson_csr(text: &str) -> Result<Vec<CsrRegSpec>, String> {
    let normalized = normalize_hjson_to_json(text);
    let root: serde_json::Value = serde_json::from_str(&normalized)
        .map_err(|e| format!("HJSON/JSON CSR parse error: {e}"))?;
    let regwidth = root.get("regwidth").and_then(json_u64).unwrap_or(32) as u32;
    let addr_step = u64::from((regwidth / 8).max(1));

    let regs_val = root
        .get("registers")
        .and_then(|v| v.as_array())
        .ok_or("HJSON CSR spec missing `registers` array")?;

    let mut cur_offset: u64 = 0;
    let mut out = Vec::new();

    let mut visit_list = |items: &[serde_json::Value]| -> Result<(), String> {
        for item in items {
            if let Some(skip) = item.get("skipto").and_then(json_u64) {
                cur_offset = skip;
                continue;
            }
            if let Some(sub) = item.get("multireg") {
                let cname = sub
                    .get("cname")
                    .or_else(|| sub.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("REG");
                let count = sub.get("count").and_then(json_u64).unwrap_or(1);
                let sw = sub
                    .get("swaccess")
                    .and_then(|v| v.as_str())
                    .unwrap_or("rw")
                    .to_ascii_uppercase();
                let resval = sub.get("resval").and_then(json_u64).unwrap_or(0);
                let regwen = sub.get("regwen").and_then(|v| v.as_str()).map(String::from);
                for idx in 0..count {
                    out.push(CsrRegSpec {
                        name: format!("{cname}_{idx}"),
                        offset: cur_offset,
                        reg_width: regwidth,
                        regwen: regwen.clone(),
                        fields: vec![CsrFieldSpec {
                            name: format!("{cname}_{idx}"),
                            lsb: 0,
                            width: regwidth,
                            access: sw.clone(),
                            reset: resval,
                            has_reset: sub.get("resval").is_some(),
                            volatile: sub
                                .get("hwqe")
                                .or_else(|| sub.get("hwext"))
                                .and_then(json_bool)
                                .unwrap_or(false),
                            rtl_path: None,
                        }],
                    });
                    cur_offset += addr_step;
                }
                continue;
            }

            let Some(rname) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some(explicit_off) = item.get("offset").and_then(json_u64) {
                cur_offset = explicit_off;
            }
            let def_sw = item
                .get("swaccess")
                .and_then(|v| v.as_str())
                .unwrap_or("rw")
                .to_ascii_uppercase();
            let def_res = item.get("resval").and_then(json_u64);
            let hwext = item.get("hwext").and_then(json_bool).unwrap_or(false);
            let regwen = item
                .get("regwen")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let reg_rtl = item
                .get("rtl_path")
                .and_then(|v| v.as_str())
                .map(String::from);

            let mut fields = Vec::new();
            if let Some(farr) = item.get("fields").and_then(|v| v.as_array()) {
                for f in farr {
                    let bits_s = f
                        .get("bits")
                        .and_then(|v| {
                            v.as_str()
                                .map(String::from)
                                .or_else(|| v.as_u64().map(|n| n.to_string()))
                        })
                        .ok_or_else(|| format!("register `{rname}` field missing `bits`"))?;
                    let (lsb, width) = parse_bit_range(&bits_s)?;
                    let fname = f
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or(rname)
                        .to_string();
                    let access = f
                        .get("swaccess")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_ascii_uppercase())
                        .unwrap_or_else(|| def_sw.clone());
                    let fres = f.get("resval").and_then(json_u64).or(def_res);
                    let volatile = hwext
                        || f.get("volatile")
                            .or_else(|| f.get("hwaccess"))
                            .and_then(|v| {
                                json_bool(v).or_else(|| {
                                    v.as_str().map(|s| {
                                        matches!(s.to_ascii_lowercase().as_str(), "hwo" | "hrw")
                                    })
                                })
                            })
                            .unwrap_or(false);
                    let rtl_path = f.get("rtl_path").and_then(|v| v.as_str()).map(String::from);
                    fields.push(CsrFieldSpec {
                        name: fname,
                        lsb,
                        width,
                        access,
                        reset: fres.unwrap_or(0),
                        has_reset: fres.is_some() || item.get("resval").is_none(),
                        volatile,
                        rtl_path,
                    });
                }
            } else {
                let (lsb, width) = match item.get("bits").and_then(|v| v.as_str()) {
                    Some(b) => parse_bit_range(b)?,
                    None => (0, regwidth),
                };
                fields.push(CsrFieldSpec {
                    name: rname.to_string(),
                    lsb,
                    width,
                    access: def_sw,
                    reset: def_res.unwrap_or(0),
                    has_reset: true,
                    volatile: hwext,
                    rtl_path: reg_rtl,
                });
            }

            fields.sort_by_key(|f| f.lsb);
            out.push(CsrRegSpec {
                name: rname.to_string(),
                offset: cur_offset,
                reg_width: regwidth,
                regwen,
                fields,
            });
            cur_offset += addr_step;
        }
        Ok(())
    };
    visit_list(regs_val)?;
    Ok(out)
}

/// Parses a CSV CSR specification: `register,offset,field,bits,access,reset[,rtl_path[,regwen]]`.
pub fn parse_csv_csr(text: &str) -> Result<Vec<CsrRegSpec>, String> {
    let mut by_reg: Vec<CsrRegSpec> = Vec::new();
    let mut reg_idx: HashMap<String, usize> = HashMap::new();

    for (lno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 6 {
            continue;
        }
        if lno == 0 && cols[0].eq_ignore_ascii_case("register") {
            continue;
        }
        let rname = cols[0].to_string();
        let offset = parse_sv_u64(cols[1])
            .ok_or_else(|| format!("CSV line {}: bad offset `{}`", lno + 1, cols[1]))?;
        let fname = cols[2].to_string();
        let (lsb, width) =
            parse_bit_range(cols[3]).map_err(|e| format!("CSV line {}: {e}", lno + 1))?;
        let access = cols[4].to_ascii_uppercase();
        let reset = parse_sv_u64(cols[5]).unwrap_or(0);
        let rtl_path = cols
            .get(6)
            .copied()
            .filter(|s| !s.is_empty())
            .map(String::from);
        let regwen = cols
            .get(7)
            .copied()
            .filter(|s| !s.is_empty())
            .map(String::from);

        let idx = match reg_idx.get(&rname) {
            Some(&i) => i,
            None => {
                let i = by_reg.len();
                by_reg.push(CsrRegSpec {
                    name: rname.clone(),
                    offset,
                    reg_width: 32,
                    regwen: regwen.clone(),
                    fields: Vec::new(),
                });
                reg_idx.insert(rname, i);
                i
            }
        };
        if by_reg[idx].regwen.is_none() && regwen.is_some() {
            by_reg[idx].regwen = regwen;
        }
        by_reg[idx].fields.push(CsrFieldSpec {
            name: fname,
            lsb,
            width,
            access,
            reset,
            has_reset: !cols[5].is_empty(),
            volatile: false,
            rtl_path,
        });
    }
    Ok(by_reg)
}

/// Parses a UVM RAL `.sv` file into [`CsrRegSpec`] entries.
pub fn parse_sv_ral_csr(path: &Path) -> Result<Vec<CsrRegSpec>, String> {
    let blocks = extract_ral_from_files(&[path.to_path_buf()])?;
    let Some(block) = blocks.into_iter().next() else {
        return Err(format!(
            "no uvm_reg_block or uvm_reg found in {}",
            path.display()
        ));
    };
    Ok(block
        .registers
        .into_iter()
        .map(|r| CsrRegSpec {
            name: r.name,
            offset: r.offset,
            reg_width: r.n_bits,
            regwen: None,
            fields: r
                .fields
                .into_iter()
                .map(|f| CsrFieldSpec {
                    name: f.name,
                    lsb: f.lsb,
                    width: f.width,
                    access: f.access,
                    reset: f.reset,
                    has_reset: f.has_reset,
                    volatile: f.volatile,
                    rtl_path: None,
                })
                .collect(),
        })
        .collect())
}
