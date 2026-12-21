//! Shared BTOR2 and SystemVerilog symbol sanitization helpers.
//!
//! Several formal apps (`cov`, `lp`, `miter`, `sec`) synthesize BTOR2 symbols
//! or SystemVerilog identifiers from hierarchical signal paths. This module
//! centralizes the character-filtering core so each caller applies a single
//! tested sanitizer while preserving its exact allowed character set and
//! empty-string fallback.

/// Sanitizes `raw` by replacing every character not accepted by `allow` with
/// `'_'`, returning `empty_fallback` if `raw` is empty.
pub(crate) fn sanitize_with(
    raw: &str,
    allow: impl Fn(char) -> bool,
    empty_fallback: &str,
) -> String {
    if raw.is_empty() {
        return empty_fallback.to_string();
    }
    raw.chars()
        .map(|c| if allow(c) { c } else { '_' })
        .collect()
}

/// Sanitizes a coverage BTOR2 symbol (`[A-Za-z0-9_.$]`, empty fallback `"n"`).
pub(crate) fn sanitize_cov_sym(raw: &str) -> String {
    sanitize_with(
        raw,
        |c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$'),
        "n",
    )
}

/// Sanitizes a low-power BTOR2 symbol (`[A-Za-z0-9_.-]`, empty fallback `"lp_sym"`).
pub(crate) fn sanitize_lp_sym(raw: &str) -> String {
    sanitize_with(
        raw,
        |c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'),
        "lp_sym",
    )
}

/// Sanitizes a miter BTOR2 symbol (replaces whitespace and `';'` with `'_'`,
/// empty fallback `"sig"`).
pub(crate) fn sanitize_btor_sym(raw: &str) -> String {
    sanitize_with(raw, |c| !c.is_whitespace() && c != ';', "sig")
}

/// Sanitizes a plain identifier (`[A-Za-z0-9_]`, empty fallback `""`).
pub(crate) fn sanitize_ident(raw: &str) -> String {
    sanitize_with(raw, |c| c.is_ascii_alphanumeric() || c == '_', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizers_preserve_expected_edge_cases() {
        assert_eq!(sanitize_btor_sym("pd;semi"), "pd_semi");
        assert_eq!(sanitize_btor_sym("a b\tc"), "a_b_c");
        assert_eq!(sanitize_btor_sym(""), "sig");
        assert_eq!(sanitize_btor_sym("top.u0.sig[3]"), "top.u0.sig[3]");

        assert_eq!(sanitize_lp_sym("pd/a:b-c.d"), "pd_a_b-c.d");
        assert_eq!(sanitize_lp_sym(""), "lp_sym");

        assert_eq!(sanitize_cov_sym("u0.sig$1[0]"), "u0.sig$1_0_");
        assert_eq!(sanitize_cov_sym(""), "n");

        assert_eq!(sanitize_ident("u0.sig-1[0]"), "u0_sig_1_0_");
        assert_eq!(sanitize_ident("αβ"), "__");
        assert_eq!(sanitize_ident(""), "");
    }
}
