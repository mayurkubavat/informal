//! Native IEEE 1685 IP-XACT XML (`.xml`) parser feeding `informal-app-csr`'s
//! canonical [`CsrRegSpec`] / [`CsrFieldSpec`] register model (`RDL-03`).

use crate::csr::{CsrFieldSpec, CsrRegSpec};
use informal_svlang::ral::parse_sv_u64;

#[derive(Debug, Clone)]
struct XmlNode {
    tag: String,
    text: String,
    children: Vec<XmlNode>,
}

impl XmlNode {
    fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.tag == name)
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children.iter().filter(move |c| c.tag == name)
    }

    fn child_text(&self, name: &str) -> Option<&str> {
        self.child(name)
            .map(|c| c.text.trim())
            .filter(|s| !s.is_empty())
    }
}

fn local_name(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .rsplit_once(':')
        .map_or(trimmed, |(_, local)| local)
        .to_string()
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn parse_xml_nodes(input: &str) -> Result<Vec<XmlNode>, String> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut roots: Vec<XmlNode> = Vec::new();

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Comment `<!-- ... -->`
            if input[i..].starts_with("<!--") {
                if let Some(end) = input[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
                return Err("IP-XACT XML: unterminated comment".to_string());
            }
            // CDATA `<![CDATA[ ... ]]>`
            if input[i..].starts_with("<![CDATA[") {
                if let Some(end) = input[i + 9..].find("]]>") {
                    let data = &input[i + 9..i + 9 + end];
                    if let Some(top) = stack.last_mut() {
                        top.text.push_str(data);
                    }
                    i += 9 + end + 3;
                    continue;
                }
                return Err("IP-XACT XML: unterminated CDATA".to_string());
            }
            // Processing instruction `<?...?>` or declaration `<!...>`
            if input[i..].starts_with("<?") {
                if let Some(end) = input[i + 2..].find("?>") {
                    i += 2 + end + 2;
                    continue;
                }
                return Err("IP-XACT XML: unterminated processing instruction".to_string());
            }
            if input[i..].starts_with("<!") {
                if let Some(end) = input[i + 2..].find('>') {
                    i += 2 + end + 1;
                    continue;
                }
                return Err("IP-XACT XML: unterminated declaration".to_string());
            }
            // Find matching `>` outside quotes
            let mut j = i + 1;
            let mut in_q: Option<u8> = None;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = in_q {
                    if b == q {
                        in_q = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    in_q = Some(b);
                } else if b == b'>' {
                    break;
                }
                j += 1;
            }
            if j >= bytes.len() {
                return Err("IP-XACT XML: unterminated tag".to_string());
            }
            let inner = input[i + 1..j].trim();
            i = j + 1;

            if let Some(close_name) = inner.strip_prefix('/') {
                let close_local = local_name(close_name);
                let Some(node) = stack.pop() else {
                    return Err(format!(
                        "IP-XACT XML: unexpected closing tag `</{close_local}>`"
                    ));
                };
                if node.tag != close_local {
                    return Err(format!(
                        "IP-XACT XML: mismatched closing tag `</{close_local}>` for `<{}>`",
                        node.tag
                    ));
                }
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    roots.push(node);
                }
            } else {
                let self_closing = inner.ends_with('/');
                let body = inner.trim_end_matches('/').trim();
                let raw_tag = body.split_whitespace().next().unwrap_or("");
                let tag = local_name(raw_tag);
                let node = XmlNode {
                    tag,
                    text: String::new(),
                    children: Vec::new(),
                };
                if self_closing {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        roots.push(node);
                    }
                } else {
                    stack.push(node);
                }
            }
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            if let Some(top) = stack.last_mut() {
                top.text.push_str(&unescape_xml(&input[start..i]));
            }
        }
    }
    if let Some(unclosed) = stack.last() {
        return Err(format!("IP-XACT XML: unclosed tag `<{}>`", unclosed.tag));
    }
    Ok(roots)
}

fn parse_ipxact_u64(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    parse_sv_u64(s).ok_or_else(|| format!("IP-XACT XML: invalid integer `{s}`"))
}

fn parse_ipxact_bool(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
}

fn extract_reset_value(node: &XmlNode) -> Result<Option<u64>, String> {
    // IEEE 1685-2014/2022: `<resets><reset><value>...</value></reset></resets>`
    if let Some(resets) = node.child("resets") {
        if let Some(r) = resets.child("reset") {
            if let Some(v) = r.child_text("value") {
                return Ok(Some(parse_ipxact_u64(v)?));
            }
        }
    }
    // IEEE 1685-2009: `<reset><value>...</value></reset>`
    if let Some(r) = node.child("reset") {
        if let Some(v) = r.child_text("value") {
            return Ok(Some(parse_ipxact_u64(v)?));
        }
    }
    Ok(None)
}

fn map_ipxact_access(
    access: Option<&str>,
    mod_write: Option<&str>,
    read_action: Option<&str>,
) -> String {
    if let Some(mw) = mod_write {
        match mw.trim().to_ascii_lowercase().as_str() {
            "onetoclear" | "one_to_clear" | "w1c" => return "RW1C".to_string(),
            "onetoset" | "one_to_set" | "w1s" => return "RW1S".to_string(),
            "zerotoclear" | "zero_to_clear" | "w0c" => return "RW0C".to_string(),
            _ => {}
        }
    }
    if let Some(ra) = read_action {
        if ra.trim().eq_ignore_ascii_case("clear") {
            return "RC".to_string();
        }
    }
    match access
        .unwrap_or("read-write")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "read-only" | "ro" => "RO".to_string(),
        "write-only" | "writeonce" | "wo" => "WO".to_string(),
        _ => "RW".to_string(),
    }
}

fn collect_registers(
    node: &XmlNode,
    base_offset: u64,
    default_width: u32,
    out: &mut Vec<CsrRegSpec>,
) -> Result<(), String> {
    let mut next_base = base_offset;
    let mut cur_width = default_width;
    if node.tag == "addressBlock" {
        if let Some(ba) = node.child_text("baseAddress") {
            next_base += parse_ipxact_u64(ba)?;
        }
        if let Some(w) = node.child_text("width") {
            cur_width = parse_ipxact_u64(w)? as u32;
        }
    } else if node.tag == "registerFile" {
        if let Some(off) = node.child_text("addressOffset") {
            next_base += parse_ipxact_u64(off)?;
        }
    } else if node.tag == "register" {
        let name = node
            .child_text("name")
            .ok_or("IP-XACT XML: <register> missing <name>")?
            .to_string();
        let offset = next_base
            + match node.child_text("addressOffset") {
                Some(o) => parse_ipxact_u64(o)?,
                None => 0,
            };
        let reg_width = match node.child_text("size") {
            Some(sz) => parse_ipxact_u64(sz)? as u32,
            None => cur_width,
        };
        let reg_access = node.child_text("access");
        let reg_volatile = parse_ipxact_bool(node.child_text("volatile"));
        let reg_reset = extract_reset_value(node)?;
        let regwen = node
            .child_text("regwen")
            .or_else(|| {
                node.child("vendorExtensions")
                    .and_then(|ve| ve.child_text("regwen"))
            })
            .map(str::to_string);

        let mut fields = Vec::new();
        for fnode in node.children_named("field") {
            let fname = fnode
                .child_text("name")
                .ok_or_else(|| format!("IP-XACT XML: <field> in `{name}` missing <name>"))?
                .to_string();
            let lsb = match fnode.child_text("bitOffset") {
                Some(b) => parse_ipxact_u64(b)? as u32,
                None => 0,
            };
            let width = match fnode.child_text("bitWidth") {
                Some(w) => parse_ipxact_u64(w)? as u32,
                None => 1,
            };
            let f_access = map_ipxact_access(
                fnode.child_text("access").or(reg_access),
                fnode.child_text("modifiedWriteValue"),
                fnode.child_text("readAction"),
            );
            let f_volatile = parse_ipxact_bool(fnode.child_text("volatile")) || reg_volatile;
            let f_reset = match extract_reset_value(fnode)? {
                Some(v) => Some(v),
                None => reg_reset.map(|rv| {
                    let mask = if width >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << width) - 1
                    };
                    (rv >> lsb) & mask
                }),
            };
            fields.push(CsrFieldSpec {
                name: fname,
                lsb,
                width,
                access: f_access,
                reset: f_reset.unwrap_or(0),
                has_reset: f_reset.is_some(),
                volatile: f_volatile,
                rtl_path: None,
            });
        }

        if fields.is_empty() {
            fields.push(CsrFieldSpec {
                name: name.to_ascii_lowercase(),
                lsb: 0,
                width: reg_width,
                access: map_ipxact_access(reg_access, None, None),
                reset: reg_reset.unwrap_or(0),
                has_reset: reg_reset.is_some(),
                volatile: reg_volatile,
                rtl_path: None,
            });
        }

        out.push(CsrRegSpec {
            name,
            offset,
            reg_width,
            regwen,
            fields,
        });
        return Ok(());
    }

    for child in &node.children {
        collect_registers(child, next_base, cur_width, out)?;
    }
    Ok(())
}

/// Parses an IEEE 1685 IP-XACT XML (`.xml`) register specification into
/// canonical [`CsrRegSpec`] entries.
pub fn parse_ipxact_csr(text: &str) -> Result<Vec<CsrRegSpec>, String> {
    let roots = parse_xml_nodes(text)?;
    let mut regs = Vec::new();
    for root in &roots {
        collect_registers(root, 0, 32, &mut regs)?;
    }
    if regs.is_empty() {
        return Err("IP-XACT XML: no <register> elements found in specification".to_string());
    }
    Ok(regs)
}
