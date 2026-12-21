//! Streaming byte-slice lexer for Synopsys Liberty (`.lib`) files.
//!
//! Tracks exact 1-based line numbers across comments, quoted strings, and
//! backslash line continuations, and provides an O(bytes) brace-depth skipper
//! for timing/power NLDM/CCS lookup tables so multi-hundred-MB foundry `.lib`
//! files stream without AST bloat.

use thiserror::Error;

/// Error returned while reading or parsing a Liberty (`.lib`) file.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LibertyError {
    /// Filesystem I/O failure when reading a `.lib` file.
    #[error("read_liberty: I/O error on `{file}`: {message}")]
    Io {
        /// Path of the file being read.
        file: String,
        /// Underlying OS error message.
        message: String,
    },
    /// Lexical or grammatical syntax error inside a `.lib` file.
    #[error("read_liberty: syntax error at {file}:{line}: {message}")]
    Syntax {
        /// Path or logical name of the Liberty source.
        file: String,
        /// 1-based line number where the error occurred.
        line: usize,
        /// Human-readable description of the syntax error.
        message: String,
    },
}

/// Lexical token kind produced by [`Lexer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokKind<'a> {
    /// Left parenthesis `(`.
    LParen,
    /// Right parenthesis `)`.
    RParen,
    /// Left brace `{`.
    LBrace,
    /// Right brace `}`.
    RBrace,
    /// Colon `:`.
    Colon,
    /// Semicolon `;`.
    Semi,
    /// Comma `,`.
    Comma,
    /// Double-quoted string literal with escapes resolved.
    Quoted(String),
    /// Unquoted identifier, number, or keyword slice.
    Atom(&'a str),
    /// End of input stream.
    Eof,
}

/// A single Liberty token annotated with its 1-based source line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tok<'a> {
    /// Token variant and payload.
    pub kind: TokKind<'a>,
    /// 1-based line number in the source file.
    pub line: usize,
}

/// Streaming lexer over a Liberty `.lib` text slice.
pub struct Lexer<'a> {
    file: String,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    peeked: Option<Tok<'a>>,
}

impl<'a> Lexer<'a> {
    /// Creates a new lexer for `src`, attributing diagnostics to `file`.
    pub fn new(src: &'a str, file: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            peeked: None,
        }
    }

    /// Returns the source file name associated with this lexer.
    pub fn file(&self) -> &str {
        &self.file
    }

    /// Returns the 1-based line number of the next token (or current cursor).
    pub fn line(&self) -> usize {
        self.peeked.as_ref().map_or(self.line, |t| t.line)
    }

    /// Constructs a [`LibertyError::Syntax`] at `line` with `message`.
    pub fn err(&self, line: usize, message: impl Into<String>) -> LibertyError {
        LibertyError::Syntax {
            file: self.file.clone(),
            line,
            message: message.into(),
        }
    }

    /// Peeks at the next token without consuming it.
    pub fn peek(&mut self) -> Result<&Tok<'a>, LibertyError> {
        if self.peeked.is_none() {
            let tok = self.scan_token()?;
            self.peeked = Some(tok);
        }
        Ok(self.peeked.as_ref().unwrap())
    }

    /// Consumes and returns the next token.
    pub fn next_tok(&mut self) -> Result<Tok<'a>, LibertyError> {
        if let Some(tok) = self.peeked.take() {
            return Ok(tok);
        }
        self.scan_token()
    }

    /// Consumes a `(` token and returns its 1-based line number.
    pub fn expect_lparen(&mut self) -> Result<usize, LibertyError> {
        let tok = self.next_tok()?;
        match tok.kind {
            TokKind::LParen => Ok(tok.line),
            other => Err(self.err(
                tok.line,
                format!("expected `(`, found {}", tok_desc(&other)),
            )),
        }
    }

    /// Consumes a `)` token and returns its 1-based line number.
    pub fn expect_rparen(&mut self) -> Result<usize, LibertyError> {
        let tok = self.next_tok()?;
        match tok.kind {
            TokKind::RParen => Ok(tok.line),
            other => Err(self.err(
                tok.line,
                format!("expected `)`, found {}", tok_desc(&other)),
            )),
        }
    }

    /// Consumes a `{` token and returns its 1-based line number.
    pub fn expect_lbrace(&mut self) -> Result<usize, LibertyError> {
        let tok = self.next_tok()?;
        match tok.kind {
            TokKind::LBrace => Ok(tok.line),
            other => Err(self.err(
                tok.line,
                format!("expected `{{`, found {}", tok_desc(&other)),
            )),
        }
    }

    /// Skips a `{ ... }` group body starting immediately AFTER the opening `{`
    /// has been consumed (or when `{` is the next token).
    pub fn skip_braced_body(&mut self, open_line: usize) -> Result<(), LibertyError> {
        // Make sure no peeked token is buffered when entering fast byte skip.
        let mut depth: usize = 1;
        if let Some(tok) = self.peeked.take() {
            match tok.kind {
                TokKind::LBrace => depth += 1,
                TokKind::RBrace => return Ok(()),
                TokKind::Eof => {
                    return Err(self.err(open_line, "unclosed `{` before end of file"));
                }
                _ => {}
            }
        }
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                b'/' if self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'*' => {
                    self.skip_block_comment()?;
                }
                b'/' if self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'/' => {
                    self.skip_line_comment();
                }
                b'"' => {
                    self.skip_string_fast()?;
                }
                b'{' => {
                    depth += 1;
                    self.pos += 1;
                }
                b'}' => {
                    depth -= 1;
                    self.pos += 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        Err(self.err(open_line, "unclosed `{` before end of file"))
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), LibertyError> {
        loop {
            while self.pos < self.bytes.len() {
                match self.bytes[self.pos] {
                    b' ' | b'\t' | b'\r' | 0x0b | 0x0c => self.pos += 1,
                    b'\n' => {
                        self.line += 1;
                        self.pos += 1;
                    }
                    b'\\' => {
                        // Line continuation: `\ \r?\n`
                        let mut k = self.pos + 1;
                        while k < self.bytes.len() && matches!(self.bytes[k], b' ' | b'\t' | b'\r')
                        {
                            k += 1;
                        }
                        if k < self.bytes.len() && self.bytes[k] == b'\n' {
                            self.line += 1;
                            self.pos = k + 1;
                        } else {
                            break;
                        }
                    }
                    _ => break,
                }
            }
            if self.pos + 1 < self.bytes.len() && self.bytes[self.pos] == b'/' {
                if self.bytes[self.pos + 1] == b'*' {
                    self.skip_block_comment()?;
                    continue;
                }
                if self.bytes[self.pos + 1] == b'/' {
                    self.skip_line_comment();
                    continue;
                }
            }
            break;
        }
        Ok(())
    }

    fn skip_line_comment(&mut self) {
        self.pos += 2;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
            self.pos += 1;
        }
    }

    fn skip_block_comment(&mut self) -> Result<(), LibertyError> {
        let start_line = self.line;
        self.pos += 2;
        while self.pos + 1 < self.bytes.len() {
            if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                self.pos += 2;
                return Ok(());
            }
            if self.bytes[self.pos] == b'\n' {
                self.line += 1;
            }
            self.pos += 1;
        }
        Err(self.err(start_line, "unterminated `/* ... */` block comment"))
    }

    fn skip_string_fast(&mut self) -> Result<(), LibertyError> {
        let start_line = self.line;
        self.pos += 1; // opening `"`
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        if self.bytes[self.pos] == b'\n' {
                            self.line += 1;
                        }
                        self.pos += 1;
                    }
                }
                b'"' => {
                    self.pos += 1;
                    return Ok(());
                }
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                _ => self.pos += 1,
            }
        }
        Err(self.err(start_line, "unterminated string literal"))
    }

    fn scan_token(&mut self) -> Result<Tok<'a>, LibertyError> {
        self.skip_ws_and_comments()?;
        let line = self.line;
        if self.pos >= self.bytes.len() {
            return Ok(Tok {
                kind: TokKind::Eof,
                line,
            });
        }
        let b = self.bytes[self.pos];
        let kind = match b {
            b'(' => {
                self.pos += 1;
                TokKind::LParen
            }
            b')' => {
                self.pos += 1;
                TokKind::RParen
            }
            b'{' => {
                self.pos += 1;
                TokKind::LBrace
            }
            b'}' => {
                self.pos += 1;
                TokKind::RBrace
            }
            b':' => {
                self.pos += 1;
                TokKind::Colon
            }
            b';' => {
                self.pos += 1;
                TokKind::Semi
            }
            b',' => {
                self.pos += 1;
                TokKind::Comma
            }
            b'"' => TokKind::Quoted(self.scan_string()?),
            _ => {
                let start = self.pos;
                while self.pos < self.bytes.len() {
                    let c = self.bytes[self.pos];
                    if c.is_ascii_whitespace()
                        || matches!(c, b'(' | b')' | b'{' | b'}' | b':' | b';' | b',' | b'"')
                    {
                        break;
                    }
                    if c == b'/'
                        && self.pos + 1 < self.bytes.len()
                        && matches!(self.bytes[self.pos + 1], b'*' | b'/')
                    {
                        break;
                    }
                    self.pos += 1;
                }
                TokKind::Atom(&self.src[start..self.pos])
            }
        };
        Ok(Tok { kind, line })
    }

    fn scan_string(&mut self) -> Result<String, LibertyError> {
        let start_line = self.line;
        self.pos += 1; // skip opening `"`
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        if self.bytes[self.pos] == b'\n' {
                            self.line += 1;
                            self.pos += 1;
                        } else if self.bytes[self.pos] == b'\r'
                            && self.pos + 1 < self.bytes.len()
                            && self.bytes[self.pos + 1] == b'\n'
                        {
                            self.line += 1;
                            self.pos += 2;
                        } else if let Some(ch) = self.src[self.pos..].chars().next() {
                            out.push(ch);
                            self.pos += ch.len_utf8();
                        }
                    }
                }
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\n' => {
                    self.line += 1;
                    out.push('\n');
                    self.pos += 1;
                }
                _ => {
                    let start = self.pos;
                    while self.pos < self.bytes.len()
                        && !matches!(self.bytes[self.pos], b'"' | b'\\' | b'\n')
                    {
                        self.pos += 1;
                    }
                    out.push_str(&self.src[start..self.pos]);
                }
            }
        }
        Err(self.err(start_line, "unterminated string literal"))
    }
}

/// Formats a human-readable description of `k` for diagnostic messages.
pub fn tok_desc(k: &TokKind<'_>) -> String {
    match k {
        TokKind::LParen => "`(`".into(),
        TokKind::RParen => "`)`".into(),
        TokKind::LBrace => "`{`".into(),
        TokKind::RBrace => "`}`".into(),
        TokKind::Colon => "`:`".into(),
        TokKind::Semi => "`;`".into(),
        TokKind::Comma => "`,`".into(),
        TokKind::Quoted(s) => format!("\"{s}\""),
        TokKind::Atom(s) => format!("`{s}`"),
        TokKind::Eof => "end of file".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_string_handles_escaped_multibyte_utf8() {
        let src = "\"prefix\\é_\\α\\€_suffix\"";
        let mut lex = Lexer::new(src, "utf8.lib");
        let tok = lex.next_tok().expect("lex utf8 string");
        assert_eq!(tok.kind, TokKind::Quoted("prefixé_α€_suffix".into()));
    }
}
