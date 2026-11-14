//! Syntax highlighting, for the code blocks of Markdown and for a repository's files and changes. A small lexer for each
//! kind of language marks its keywords, strings, comments, numbers, functions, types and the like, a line at a time:
//! what goes on past a line's end (a block comment, a long string) carries to the next. Its tables are constants, so
//! nothing is set up before the first block is drawn.
//!
//! Every character of the code is HTML-escaped. The only tags written are its own spans, whose classes the stylesheet
//! colours with the theme's syntax tokens.

/// A language highlighted here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    C,
    Cpp,
    Css,
    Diff,
    Html,
    JavaScript,
    Json,
    Markdown,
    Python,
    Rust,
    Shell,
    Toml,
    TypeScript,
    Wgsl,
    Yaml,
}

impl Lang {
    /// The language a fenced code block's tag names (`rust`, `sh`, `ts`), if it is one known here.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let word = tag.split(|c: char| c.is_whitespace() || c == ',' || c == '{').next()?;
        Self::named(&word.to_ascii_lowercase())
    }

    /// The language of a file, by its name or its extension, if it is one known here.
    pub fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit('/').next()?.to_ascii_lowercase();
        match name.as_str() {
            "cargo.lock" | "pipfile" | "poetry.lock" => return Some(Self::Toml),
            ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zprofile" | ".envrc" => return Some(Self::Shell),
            _ => {}
        }
        Self::named(name.rsplit_once('.')?.1)
    }

    /// The language a tag or an extension names.
    fn named(word: &str) -> Option<Self> {
        Some(match word {
            "c" | "h" => Self::C,
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Self::Cpp,
            "css" => Self::Css,
            "diff" | "patch" => Self::Diff,
            "html" | "htm" | "xhtml" | "xml" | "svg" => Self::Html,
            "javascript" | "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "json" | "jsonc" | "json5" | "jsonl" | "webmanifest" | "excalidraw" => Self::Json,
            "markdown" | "md" => Self::Markdown,
            "python" | "py" | "pyi" | "pyw" => Self::Python,
            "rust" | "rs" => Self::Rust,
            "shell" | "sh" | "bash" | "zsh" | "ksh" => Self::Shell,
            "toml" => Self::Toml,
            "typescript" | "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "wgsl" => Self::Wgsl,
            "yaml" | "yml" => Self::Yaml,
            _ => return None,
        })
    }

    /// Its name, for a code block's `language-` class.
    pub fn name(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Css => "css",
            Self::Diff => "diff",
            Self::Html => "html",
            Self::JavaScript => "javascript",
            Self::Json => "json",
            Self::Markdown => "markdown",
            Self::Python => "python",
            Self::Rust => "rust",
            Self::Shell => "shell",
            Self::Toml => "toml",
            Self::TypeScript => "typescript",
            Self::Wgsl => "wgsl",
            Self::Yaml => "yaml",
        }
    }
}

/// The longest text coloured, in bytes: a longer one is only escaped, as colouring it would slow the page down.
pub const MAX_LENGTH: usize = 1 << 20;

/// `code` as HTML, highlighted as `lang`, or only escaped when no language is known or it is too long.
pub fn to_html(code: &str, lang: Option<Lang>) -> String {
    let mut out = String::with_capacity(code.len() + code.len() / 2);
    match lang.filter(|_| code.len() <= MAX_LENGTH) {
        Some(lang) => {
            let mut highlighter = Highlighter::new(lang);
            for (i, line) in code.split('\n').enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                highlighter.line(line, &mut out);
            }
        }
        None => escape_into(&mut out, code),
    }
    out
}

/// Writes `text` to `out`, escaped for HTML.
pub fn escape_into(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
}

/// What a piece of code is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Keyword,
    String,
    Comment,
    /// A number, or a constant (`true`, `None`, `MAX_LEN`).
    Number,
    Function,
    Type,
    /// A key (in JSON, TOML or YAML), a CSS property, an HTML attribute.
    Property,
    /// What is about the code more than in it: attributes, decorators, macros, directives, variables in a shell.
    Meta,
    /// A Markdown heading.
    Heading,
    Strong,
    Emphasis,
    /// A line a diff adds, or removes.
    Added,
    Removed,
}

impl Kind {
    /// Its class, which the stylesheet colours.
    fn class(self) -> &'static str {
        match self {
            Self::Keyword => "hl-keyword",
            Self::String => "hl-string",
            Self::Comment => "hl-comment",
            Self::Number => "hl-number",
            Self::Function => "hl-function",
            Self::Type => "hl-type",
            Self::Property => "hl-property",
            Self::Meta => "hl-meta",
            Self::Heading => "hl-heading",
            Self::Strong => "hl-strong",
            Self::Emphasis => "hl-emphasis",
            Self::Added => "hl-added",
            Self::Removed => "hl-removed",
        }
    }
}

/// Writes `text` to `out` in a span of `kind`'s class, escaped (nothing if it is empty).
fn span(out: &mut String, kind: Kind, text: &str) {
    if text.is_empty() {
        return;
    }
    out.push_str("<span class=\"");
    out.push_str(kind.class());
    out.push_str("\">");
    escape_into(out, text);
    out.push_str("</span>");
}

/// Writes `text` to `out`, in a span of `kind` if it has one.
fn put(out: &mut String, kind: Option<Kind>, text: &str) {
    match kind {
        Some(kind) => span(out, kind, text),
        None => escape_into(out, text),
    }
}

/// Highlights a text a line at a time, keeping what a line leaves open for the next.
pub struct Highlighter(Lexer);

enum Lexer {
    Code(Code),
    Css(Css),
    Diff,
    Html(Html),
    Markdown(Markdown),
    Shell(Shell),
    Toml(Toml),
    Yaml(Yaml),
}

impl Highlighter {
    pub fn new(lang: Lang) -> Self {
        Self(match lang {
            Lang::C => Lexer::Code(Code::new(&C)),
            Lang::Cpp => Lexer::Code(Code::new(&CPP)),
            Lang::Css => Lexer::Css(Css::default()),
            Lang::Diff => Lexer::Diff,
            Lang::Html => Lexer::Html(Html::default()),
            Lang::JavaScript => Lexer::Code(Code::new(&JAVASCRIPT)),
            Lang::Json => Lexer::Code(Code::new(&JSON)),
            Lang::Markdown => Lexer::Markdown(Markdown::default()),
            Lang::Python => Lexer::Code(Code::new(&PYTHON)),
            Lang::Rust => Lexer::Code(Code::new(&RUST)),
            Lang::Shell => Lexer::Shell(Shell::default()),
            Lang::Toml => Lexer::Toml(Toml::default()),
            Lang::TypeScript => Lexer::Code(Code::new(&TYPESCRIPT)),
            Lang::Wgsl => Lexer::Code(Code::new(&WGSL)),
            Lang::Yaml => Lexer::Yaml(Yaml::default()),
        })
    }

    /// Writes one line (without its line break) to `out`, highlighted.
    pub fn line(&mut self, line: &str, out: &mut String) {
        let (body, return_char) = match line.strip_suffix('\r') {
            Some(body) => (body, true),
            None => (line, false),
        };
        match &mut self.0 {
            Lexer::Code(lexer) => lexer.line(body, out),
            Lexer::Css(lexer) => lexer.line(body, out),
            Lexer::Diff => diff_line(body, out),
            Lexer::Html(lexer) => lexer.line(body, out),
            Lexer::Markdown(lexer) => lexer.line(body, out),
            Lexer::Shell(lexer) => lexer.line(body, out),
            Lexer::Toml(lexer) => lexer.line(body, out),
            Lexer::Yaml(lexer) => lexer.line(body, out),
        }
        if return_char {
            out.push('\r');
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Pieces every lexer reads.
// ---------------------------------------------------------------------------------------------------------------------

/// The length of the run of spaces and tabs that starts `s`.
fn space_len(s: &str) -> usize {
    s.find(|c: char| !c.is_ascii_whitespace()).unwrap_or(s.len())
}

/// The length of the name that starts `s` (0 if none does); `$` is part of a name in JavaScript.
fn ident_len(s: &str, dollar: bool) -> usize {
    let mut chars = s.char_indices();
    match chars.next() {
        Some((_, c)) if c.is_alphabetic() || c == '_' || (dollar && c == '$') => {}
        _ => return 0,
    }
    chars.find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || (dollar && c == '$'))).map_or(s.len(), |(i, _)| i)
}

/// The length of the number that starts `s`: digits, a fraction, an exponent, a suffix (`1_000u32`, `0x1F`, `2.5e-3`).
fn number_len(s: &str) -> usize {
    let b = s.as_bytes();
    let hex = b.len() > 1 && b[0] == b'0' && matches!(b[1], b'x' | b'X');
    let mut fraction = false;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if !hex && matches!(c, b'e' | b'E') && matches!(b.get(i + 1), Some(b'+' | b'-')) {
            if b.get(i + 2).is_some_and(u8::is_ascii_digit) {
                i += 3;
                continue;
            }
            return i + 1;
        }
        if c.is_ascii_alphanumeric() || c == b'_' {
            i += 1;
        } else if c == b'.' && !fraction && !hex && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
            fraction = true;
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// The length of the character that starts `s`.
fn char_len(s: &str) -> usize {
    s.chars().next().map_or(0, char::len_utf8)
}

/// How a string ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Close {
    quote: u8,
    /// At three quotes (Python's long strings, TOML's).
    triple: bool,
    /// Followed by this many `#` (Rust's raw strings).
    hashes: u8,
    /// Whether `\` escapes the next character.
    escapes: bool,
}

impl Close {
    fn quote(quote: u8) -> Self {
        Self { quote, triple: false, hashes: 0, escapes: true }
    }

    fn literal(quote: u8) -> Self {
        Self { quote, triple: false, hashes: 0, escapes: false }
    }

    fn triple(quote: u8, escapes: bool) -> Self {
        Self { quote, triple: true, hashes: 0, escapes }
    }
}

/// Where a string closed by `close` ends in `s` (read from inside it): just after its close, if `s` has it.
fn string_end(s: &str, close: Close) -> Option<usize> {
    let b = s.as_bytes();
    let quotes = if close.triple { 3 } else { 1 };
    let hashes = usize::from(close.hashes);
    let mut i = 0;
    while i < b.len() {
        if close.escapes && b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == close.quote {
            let end = i + quotes;
            if b.len() >= end + hashes
                && b[i..end].iter().all(|&c| c == close.quote)
                && b[end..end + hashes].iter().all(|&c| c == b'#')
            {
                return Some(end + hashes);
            }
        }
        i += 1;
    }
    None
}

/// Whether `word` is in `list`, which is sorted.
fn listed(list: &[&str], word: &str) -> bool {
    list.binary_search(&word).is_ok()
}

/// Whether a name is written as a constant's: in capitals, two characters or more (`MAX_LINES`).
fn constant_case(word: &str) -> bool {
    word.len() > 1
        && word.bytes().any(|b| b.is_ascii_uppercase())
        && word.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Whether a name starts with a capital, as a type's does.
fn capitalised(word: &str) -> bool {
    word.chars().next().is_some_and(char::is_uppercase)
}

// ---------------------------------------------------------------------------------------------------------------------
// The C family and its cousins: Rust, C, C++, JavaScript, TypeScript, Python, WGSL, JSON.
// ---------------------------------------------------------------------------------------------------------------------

/// Which member of the family: what each has of its own (raw strings, directives, regular expressions…).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Rust,
    C,
    JavaScript,
    Python,
    Wgsl,
    Json,
}

/// What sets a language of the family apart. Every list is sorted.
struct Spec {
    family: Family,
    keywords: &'static [&'static str],
    /// The built-in types.
    types: &'static [&'static str],
    /// The constants that are words (`true`, `None`).
    constants: &'static [&'static str],
    /// The keywords whose next name is a function's (`fn`), and a type's (`struct`).
    function_words: &'static [&'static str],
    type_words: &'static [&'static str],
    /// What starts a comment to the line's end.
    line_comment: &'static str,
    /// Whether `/* */` comments exist, and whether they nest.
    block_comments: bool,
    nested_comments: bool,
}

static RUST: Spec = Spec {
    family: Family::Rust,
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if",
        "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "static", "struct",
        "super", "trait", "type", "union", "unsafe", "use", "where", "while", "yield",
    ],
    types: &[
        "Self", "bool", "char", "f32", "f64", "i128", "i16", "i32", "i64", "i8", "isize", "str", "u128", "u16", "u32", "u64",
        "u8", "usize",
    ],
    constants: &["false", "true"],
    function_words: &["fn"],
    type_words: &["enum", "struct", "trait", "type", "union"],
    line_comment: "//",
    block_comments: true,
    nested_comments: true,
};

static C: Spec = Spec {
    family: Family::C,
    keywords: &[
        "_Alignas",
        "_Alignof",
        "_Atomic",
        "_Generic",
        "_Noreturn",
        "_Static_assert",
        "_Thread_local",
        "auto",
        "break",
        "case",
        "const",
        "continue",
        "default",
        "do",
        "else",
        "enum",
        "extern",
        "for",
        "goto",
        "if",
        "inline",
        "register",
        "restrict",
        "return",
        "sizeof",
        "static",
        "struct",
        "switch",
        "typedef",
        "union",
        "volatile",
        "while",
    ],
    types: &[
        "FILE",
        "_Bool",
        "bool",
        "char",
        "double",
        "float",
        "int",
        "int16_t",
        "int32_t",
        "int64_t",
        "int8_t",
        "intptr_t",
        "long",
        "ptrdiff_t",
        "short",
        "signed",
        "size_t",
        "ssize_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "uint8_t",
        "uintptr_t",
        "unsigned",
        "void",
        "wchar_t",
    ],
    constants: &["NULL", "false", "true"],
    function_words: &[],
    type_words: &["enum", "struct", "union"],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
};

static CPP: Spec = Spec {
    family: Family::C,
    keywords: &[
        "alignas",
        "alignof",
        "and",
        "asm",
        "auto",
        "break",
        "case",
        "catch",
        "class",
        "co_await",
        "co_return",
        "co_yield",
        "concept",
        "const",
        "const_cast",
        "consteval",
        "constexpr",
        "constinit",
        "continue",
        "decltype",
        "default",
        "delete",
        "do",
        "dynamic_cast",
        "else",
        "enum",
        "explicit",
        "export",
        "extern",
        "for",
        "friend",
        "goto",
        "if",
        "inline",
        "mutable",
        "namespace",
        "new",
        "noexcept",
        "not",
        "operator",
        "or",
        "private",
        "protected",
        "public",
        "register",
        "reinterpret_cast",
        "requires",
        "return",
        "sizeof",
        "static",
        "static_assert",
        "static_cast",
        "struct",
        "switch",
        "template",
        "this",
        "thread_local",
        "throw",
        "try",
        "typedef",
        "typeid",
        "typename",
        "union",
        "using",
        "virtual",
        "volatile",
        "while",
    ],
    types: &[
        "FILE",
        "bool",
        "char",
        "char16_t",
        "char32_t",
        "char8_t",
        "double",
        "float",
        "int",
        "int16_t",
        "int32_t",
        "int64_t",
        "int8_t",
        "intptr_t",
        "long",
        "ptrdiff_t",
        "short",
        "signed",
        "size_t",
        "ssize_t",
        "uint16_t",
        "uint32_t",
        "uint64_t",
        "uint8_t",
        "uintptr_t",
        "unsigned",
        "void",
        "wchar_t",
    ],
    constants: &["NULL", "false", "nullptr", "true"],
    function_words: &[],
    type_words: &["class", "enum", "struct", "union"],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
};

static JAVASCRIPT: Spec = Spec {
    family: Family::JavaScript,
    keywords: &[
        "as",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "default",
        "delete",
        "do",
        "else",
        "export",
        "extends",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "import",
        "in",
        "instanceof",
        "let",
        "new",
        "of",
        "return",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "try",
        "typeof",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ],
    types: &[],
    constants: &["Infinity", "NaN", "false", "null", "true", "undefined"],
    function_words: &["function"],
    type_words: &["class"],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
};

static TYPESCRIPT: Spec = Spec {
    family: Family::JavaScript,
    keywords: &[
        "abstract",
        "as",
        "asserts",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "debugger",
        "declare",
        "default",
        "delete",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "implements",
        "import",
        "in",
        "infer",
        "instanceof",
        "interface",
        "is",
        "keyof",
        "let",
        "namespace",
        "new",
        "of",
        "override",
        "private",
        "protected",
        "public",
        "readonly",
        "return",
        "satisfies",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "try",
        "type",
        "typeof",
        "var",
        "void",
        "while",
        "with",
        "yield",
    ],
    types: &["any", "bigint", "boolean", "never", "number", "object", "string", "symbol", "unknown"],
    constants: &["Infinity", "NaN", "false", "null", "true", "undefined"],
    function_words: &["function"],
    type_words: &["class", "enum", "interface", "type"],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
};

static PYTHON: Spec = Spec {
    family: Family::Python,
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except",
        "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise",
        "return", "try", "while", "with", "yield",
    ],
    types: &[
        "bool",
        "bytearray",
        "bytes",
        "complex",
        "dict",
        "float",
        "frozenset",
        "int",
        "list",
        "object",
        "set",
        "str",
        "tuple",
    ],
    constants: &["Ellipsis", "False", "None", "NotImplemented", "True"],
    function_words: &["def"],
    type_words: &["class"],
    line_comment: "#",
    block_comments: false,
    nested_comments: false,
};

static WGSL: Spec = Spec {
    family: Family::Wgsl,
    keywords: &[
        "alias",
        "break",
        "case",
        "const",
        "const_assert",
        "continue",
        "continuing",
        "default",
        "diagnostic",
        "discard",
        "else",
        "enable",
        "fn",
        "for",
        "function",
        "if",
        "let",
        "loop",
        "override",
        "private",
        "read",
        "read_write",
        "requires",
        "return",
        "storage",
        "struct",
        "switch",
        "uniform",
        "var",
        "while",
        "workgroup",
        "write",
    ],
    types: &["array", "atomic", "bool", "f16", "f32", "i32", "ptr", "sampler", "sampler_comparison", "u32"],
    constants: &["false", "true"],
    function_words: &["fn"],
    type_words: &["alias", "struct"],
    line_comment: "//",
    block_comments: true,
    nested_comments: true,
};

static JSON: Spec = Spec {
    family: Family::Json,
    keywords: &[],
    types: &[],
    constants: &["false", "null", "true"],
    function_words: &[],
    type_words: &[],
    line_comment: "//",
    block_comments: true,
    nested_comments: false,
};

/// WGSL's vector, matrix and texture types, too many to list (`vec3f`, `mat4x4<f32>`, `texture_2d`).
fn wgsl_type(word: &str) -> bool {
    let b = word.as_bytes();
    let suffix = |rest: &[u8]| rest.is_empty() || (rest.len() == 1 && b"fhiu".contains(&rest[0]));
    let size = |c: u8| (b'2'..=b'4').contains(&c);
    match b {
        [b'v', b'e', b'c', n, rest @ ..] => size(*n) && suffix(rest),
        [b'm', b'a', b't', c, b'x', r, rest @ ..] => size(*c) && size(*r) && (rest.is_empty() || rest == b"f" || rest == b"h"),
        _ => word.starts_with("texture_"),
    }
}

/// What the last line left open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Open {
    Nothing,
    /// A block comment, this deep.
    Comment(u32),
    String(Close),
}

/// A language of the C family, or a cousin.
struct Code {
    spec: &'static Spec,
    open: Open,
    /// What the next name is, after a keyword that names something (`fn`, `class`).
    naming: Option<Kind>,
    /// Whether a `/` here would start a regular expression (in JavaScript): after an operator, not after a value.
    regex_ok: bool,
}

impl Code {
    fn new(spec: &'static Spec) -> Self {
        Self { spec, open: Open::Nothing, naming: None, regex_ok: true }
    }

    fn line(&mut self, line: &str, out: &mut String) {
        let mut i = self.resume(line, out);
        while i < line.len() {
            i += self.token(line, i, out);
        }
    }

    /// Writes what the last line left open, as far as it goes in this one: returns where the rest starts.
    fn resume(&mut self, line: &str, out: &mut String) -> usize {
        match self.open {
            Open::Nothing => 0,
            Open::Comment(depth) => {
                let (end, depth) = comment_end(line, depth, self.spec.nested_comments);
                span(out, Kind::Comment, &line[..end]);
                self.open = if depth == 0 { Open::Nothing } else { Open::Comment(depth) };
                end
            }
            Open::String(close) => {
                let end = string_end(line, close);
                let len = end.unwrap_or(line.len());
                span(out, Kind::String, &line[..len]);
                if end.is_some() || !self.runs_on(close, line) {
                    self.open = Open::Nothing;
                }
                self.regex_ok = false;
                len
            }
        }
    }

    /// Whether a string left open at the end of `line` goes on to the next.
    fn runs_on(&self, close: Close, line: &str) -> bool {
        close.triple
            || close.hashes > 0
            || close.quote == b'`'
            || (self.spec.family == Family::Rust && close.quote == b'"')
            || (self.spec.family != Family::Json && line.ends_with('\\'))
    }

    /// Writes a string from its opening quote at `start` in `line` (its prefix before it, from `from`): returns its end.
    fn string(&mut self, line: &str, from: usize, start: usize, close: Close, out: &mut String) -> usize {
        let opening = if close.triple { 3 } else { 1 } + usize::from(close.hashes);
        let inside = start + opening.min(line.len() - start);
        let end = string_end(&line[inside..], close).map(|end| inside + end);
        let to = end.unwrap_or(line.len());
        let mut kind = Kind::String;
        // In JSON, a string before a colon is a key.
        if self.spec.family == Family::Json && line[to..].trim_start().starts_with(':') {
            kind = Kind::Property;
        }
        span(out, kind, &line[from..to]);
        if end.is_none() && self.runs_on(close, line) {
            self.open = Open::String(close);
        }
        self.regex_ok = false;
        to - from
    }

    /// Writes the token at `i` in `line`: returns its length.
    fn token(&mut self, line: &str, i: usize, out: &mut String) -> usize {
        let spec = self.spec;
        let family = spec.family;
        let rest = &line[i..];
        let c = rest.as_bytes()[0];
        if c.is_ascii_whitespace() {
            let n = space_len(rest);
            escape_into(out, &rest[..n]);
            return n;
        }
        if rest.starts_with(spec.line_comment) {
            span(out, Kind::Comment, rest);
            return rest.len();
        }
        if spec.block_comments && rest.starts_with("/*") {
            let (end, depth) = comment_end(&rest[2..], 1, spec.nested_comments);
            span(out, Kind::Comment, &rest[..2 + end]);
            if depth > 0 {
                self.open = Open::Comment(depth);
            }
            return 2 + end;
        }
        let at_line_start = line[..i].trim().is_empty();
        match (family, c) {
            // Rust's attributes: `#[derive(Debug)]`, `#![allow(…)]`.
            (Family::Rust, b'#') if rest.starts_with("#[") || rest.starts_with("#![") => {
                let n = bracket_end(rest).unwrap_or(rest.len());
                span(out, Kind::Meta, &rest[..n]);
                return n;
            }
            (Family::Rust, b'\'') => return self.quote_or_lifetime(rest, out),
            // C's directives: `#include <stdio.h>`, `#define`.
            (Family::C, b'#') if at_line_start => {
                let word = 1 + space_len(&rest[1..]);
                let n = word + ident_len(&rest[word..], false);
                span(out, Kind::Meta, &rest[..n]);
                let directive = &rest[word..n];
                let after = n + space_len(&rest[n..]);
                escape_into(out, &rest[n..after]);
                if matches!(directive, "include" | "import") && rest[after..].starts_with('<') {
                    let close = rest[after..].find('>').map_or(rest.len(), |end| after + end + 1);
                    span(out, Kind::String, &rest[after..close]);
                    return close;
                }
                return after;
            }
            // Decorators and attributes: `@property`, `@Component`, `@vertex`.
            (Family::Python | Family::JavaScript | Family::Wgsl, b'@') => {
                let n = 1 + ident_len(&rest[1..], false);
                let n = n + dotted_len(&rest[n..]);
                put(out, (n > 1).then_some(Kind::Meta), &rest[..n]);
                self.regex_ok = true;
                return n;
            }
            (Family::JavaScript, b'`') => return self.string(line, i, i, Close::quote(b'`'), out),
            (Family::JavaScript, b'/') if self.regex_ok => {
                if let Some(n) = regex_len(rest) {
                    span(out, Kind::String, &rest[..n]);
                    self.regex_ok = false;
                    return n;
                }
            }
            (Family::Python, b'"' | b'\'') if rest.len() >= 3 && rest.as_bytes()[1] == c && rest.as_bytes()[2] == c => {
                return self.string(line, i, i, Close::triple(c, true), out);
            }
            (_, b'"') => return self.string(line, i, i, Close::quote(b'"'), out),
            (Family::JavaScript | Family::Python | Family::C | Family::Json, b'\'') => {
                return self.string(line, i, i, Close::quote(b'\''), out);
            }
            _ => {}
        }
        if c.is_ascii_digit() {
            let n = number_len(rest);
            span(out, Kind::Number, &rest[..n]);
            self.naming = None;
            self.regex_ok = false;
            return n;
        }
        // A string's prefix: Rust's `r#"…"#`, `b"…"`, `b'…'`; Python's `f"…"`, `rb'…'`.
        if let Some((prefix, close)) = self.prefixed_string(rest) {
            if family == Family::Rust && close.quote == b'\'' {
                let n = prefix + char_literal_len(&rest[prefix..]).unwrap_or(1);
                span(out, Kind::String, &rest[..n]);
                return n;
            }
            return self.string(line, i, i + prefix, close, out);
        }
        let n = ident_len(rest, family == Family::JavaScript);
        if n > 0 {
            return self.word(rest, n, out);
        }
        // Anything else is punctuation, or a character that starts nothing.
        let n = char_len(rest);
        escape_into(out, &rest[..n]);
        if !(c == b'*' && self.naming.is_some()) {
            self.naming = None;
        }
        self.regex_ok = !matches!(c, b')' | b']');
        n
    }

    /// A string prefix that starts `rest`, if one does: its length and how the string ends.
    fn prefixed_string(&self, rest: &str) -> Option<(usize, Close)> {
        let b = rest.as_bytes();
        match self.spec.family {
            Family::Rust => {
                let letters = b.iter().take_while(|c| matches!(c, b'b' | b'c' | b'r')).count().min(2);
                let raw = b[..letters].contains(&b'r');
                let hashes = b[letters..].iter().take_while(|&&c| c == b'#').count();
                let quote = *b.get(letters + hashes)?;
                let valid = matches!(&b[..letters], b"r" | b"b" | b"c" | b"br" | b"cr");
                match quote {
                    b'"' if valid && (raw || hashes == 0) => Some((
                        letters,
                        Close { quote, triple: false, hashes: u8::try_from(hashes).unwrap_or(u8::MAX), escapes: !raw },
                    )),
                    b'\'' if &b[..letters] == b"b" && hashes == 0 => Some((1, Close::quote(b'\''))),
                    _ => None,
                }
            }
            Family::Python => {
                let letters = b.iter().take_while(|c| b"rRbBuUfF".contains(c)).count();
                let prefix = rest[..letters].to_ascii_lowercase();
                let quote = *b.get(letters)?;
                if !matches!(prefix.as_str(), "r" | "b" | "u" | "f" | "rb" | "br" | "fr" | "rf")
                    || !matches!(quote, b'"' | b'\'')
                {
                    return None;
                }
                let triple = b.len() >= letters + 3 && b[letters + 1] == quote && b[letters + 2] == quote;
                Some((letters, if triple { Close::triple(quote, true) } else { Close::quote(quote) }))
            }
            _ => None,
        }
    }

    /// Writes the name of length `n` that starts `rest`, coloured by what it is: returns its length.
    fn word(&mut self, rest: &str, n: usize, out: &mut String) -> usize {
        let spec = self.spec;
        let word = &rest[..n];
        let after = &rest[n..];
        let called = after.trim_start().starts_with('(') || (spec.family == Family::Rust && after.starts_with("::<"));
        let mut len = n;
        let kind = if let Some(kind) = self.naming.take() {
            Some(kind)
        } else if listed(spec.keywords, word) {
            if listed(spec.function_words, word) {
                self.naming = Some(Kind::Function);
            } else if listed(spec.type_words, word) {
                self.naming = Some(Kind::Type);
            }
            Some(Kind::Keyword)
        } else if listed(spec.constants, word) {
            Some(Kind::Number)
        } else if listed(spec.types, word) || (spec.family == Family::Wgsl && wgsl_type(word)) {
            Some(Kind::Type)
        } else if spec.family == Family::Rust && after.starts_with('!') && !after.starts_with("!=") {
            // A macro: `println!`, `vec!`.
            len += 1;
            Some(Kind::Meta)
        } else if constant_case(word) {
            Some(if called { Kind::Function } else { Kind::Number })
        } else if capitalised(word) && spec.family != Family::Json {
            Some(Kind::Type)
        } else if called {
            Some(Kind::Function)
        } else {
            None
        };
        put(out, kind, &rest[..len]);
        // After a value, `/` divides; after a keyword (`return /x/`), it starts a regular expression.
        self.regex_ok = kind == Some(Kind::Keyword) && !matches!(word, "this" | "super");
        len
    }

    /// Writes what starts at a `'` in Rust: a character (`'a'`, `'\n'`), a lifetime or a label (`'a`, `'outer`), or the
    /// quote alone.
    fn quote_or_lifetime(&mut self, rest: &str, out: &mut String) -> usize {
        if let Some(n) = char_literal_len(rest) {
            span(out, Kind::String, &rest[..n]);
            self.regex_ok = false;
            return n;
        }
        let n = ident_len(&rest[1..], false);
        put(out, (n > 0).then_some(Kind::Meta), &rest[..1 + n]);
        1 + n
    }
}

/// The length of the character literal that starts `s` (`'a'`, `'\n'`, `'\u{1F600}'`), if one does.
fn char_literal_len(s: &str) -> Option<usize> {
    let inside = &s[1..];
    if inside.starts_with('\\') {
        return string_end(inside, Close::quote(b'\'')).map(|end| 1 + end).filter(|&n| n <= 12);
    }
    let first = char_len(inside);
    (first > 0 && inside[first..].starts_with('\'')).then_some(first + 2)
}

/// Reads a block comment from its inside, `depth` deep: returns how far it goes in `s`, and how deep it still is there.
fn comment_end(s: &str, mut depth: u32, nested: bool) -> (usize, u32) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return (i, 0);
            }
        } else if nested && b[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    (b.len(), depth)
}

/// The length of a bracketed group that starts `s` (at its `[`), to its matching `]`, if the line has it.
fn bracket_end(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(_), b'\\') => i += 1,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, b'"') => quote = Some(b'"'),
            (None, b'[') => depth += 1,
            (None, b']') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The length of the `.name.name` that follows a decorator's first name (`@app.route`).
fn dotted_len(s: &str) -> usize {
    let mut n = 0;
    while s[n..].starts_with('.') {
        let len = ident_len(&s[n + 1..], false);
        if len == 0 {
            break;
        }
        n += 1 + len;
    }
    n
}

/// The length of the regular expression that starts `s` (`/a+b/gi`), if the line closes it.
fn regex_len(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut class = false;
    let mut i = 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => {
                if i == 1 {
                    return None;
                }
                let flags = b[i + 1..].iter().take_while(|c| c.is_ascii_alphabetic()).count();
                return Some(i + 1 + flags);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------------------------------------------------
// Shell.
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Shell {
    /// A quoted string that goes on from the last line (its quote), or a here-document (its end, and whether the end
    /// may be indented with tabs).
    quote: Option<u8>,
    heredoc: Option<(String, bool)>,
    /// A here-document started on this line, read from the next.
    pending: Option<(String, bool)>,
    /// Whether the last line ended with a backslash, carrying its command on.
    continued: bool,
    /// Command substitutions `$(` open.
    depth: u32,
    /// `case` statements open, whose patterns stand where commands do.
    cases: u32,
}

/// The words of a shell's grammar, sorted.
const SHELL_KEYWORDS: &[&str] = &[
    "case", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in", "select", "then", "time", "until",
    "while",
];

/// What follows a shell keyword, in a command's first place: another command, or a name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    Command,
    Argument,
    /// A loop's variable (`for x`), then `in`.
    Name,
    In,
    /// A function's name (`function deploy`).
    Function,
    /// Arguments that may be assignments (after `export`).
    Assignments,
}

impl Next {
    /// What follows a value that is not a word (a string, a variable): in a command's first place, it is the command.
    fn after_value(self) -> Self {
        match self {
            Self::Name => Self::In,
            Self::Assignments => Self::Assignments,
            _ => Self::Argument,
        }
    }
}

impl Shell {
    fn line(&mut self, line: &str, out: &mut String) {
        if let Some((end, tabs)) = self.heredoc.clone() {
            let body = if tabs { line.trim_start_matches('\t') } else { line };
            if body == end {
                escape_into(out, &line[..line.len() - body.len()]);
                span(out, Kind::Meta, body);
                self.heredoc = None;
            } else {
                span(out, Kind::String, line);
            }
            return;
        }
        let mut next = if self.continued { Next::Argument } else { Next::Command };
        let mut i = 0;
        if let Some(quote) = self.quote.take() {
            let end = if quote == b'"' {
                shell_double(line, 0, out)
            } else {
                let end = line.find('\'').map(|at| at + 1);
                span(out, Kind::String, &line[..end.unwrap_or(line.len())]);
                end
            };
            match end {
                Some(end) => i = end,
                None => {
                    self.quote = Some(quote);
                    return;
                }
            }
            next = Next::Argument;
        }
        while i < line.len() {
            let rest = &line[i..];
            let c = rest.as_bytes()[0];
            let word_start = i == 0 || line[..i].ends_with(|c: char| c.is_whitespace() || ";|&()".contains(c));
            let n = match c {
                _ if c.is_ascii_whitespace() => {
                    let n = space_len(rest);
                    escape_into(out, &rest[..n]);
                    n
                }
                b'#' if word_start => {
                    span(out, Kind::Comment, rest);
                    rest.len()
                }
                b'\'' => {
                    let end = rest[1..].find('\'').map(|at| at + 2);
                    span(out, Kind::String, &rest[..end.unwrap_or(rest.len())]);
                    if end.is_none() {
                        self.quote = Some(b'\'');
                    }
                    next = next.after_value();
                    end.unwrap_or(rest.len())
                }
                b'"' => {
                    let end = shell_double(rest, 1, out);
                    if end.is_none() {
                        self.quote = Some(b'"');
                    }
                    next = next.after_value();
                    end.unwrap_or(rest.len())
                }
                b'$' if rest.starts_with("$(") => {
                    let n = if rest.starts_with("$((") { 3 } else { 2 };
                    span(out, Kind::Meta, &rest[..n]);
                    self.depth += 1;
                    next = Next::Command;
                    n
                }
                b'$' => {
                    let n = variable_len(rest);
                    put(out, (n > 1).then_some(Kind::Meta), &rest[..n]);
                    next = next.after_value();
                    n
                }
                b'<' if rest.starts_with("<<") && !rest.starts_with("<<<") => {
                    let (n, heredoc) = heredoc_start(rest);
                    let operator = if heredoc.as_ref().is_some_and(|(_, tabs)| *tabs) { 3 } else { 2 };
                    escape_into(out, &rest[..operator]);
                    put(out, heredoc.is_some().then_some(Kind::Meta), &rest[operator..n]);
                    if heredoc.is_some() {
                        self.pending = heredoc;
                    }
                    n
                }
                b')' => {
                    escape_into(out, ")");
                    if self.depth > 0 {
                        self.depth -= 1;
                        next = Next::Argument;
                    } else {
                        // A pattern of a `case`, followed by its commands.
                        next = Next::Command;
                    }
                    1
                }
                b'{' | b'}' | b'!' if !rest[1..].is_empty() && !rest[1..].starts_with(char::is_whitespace) => {
                    self.word(rest, &mut next, out)
                }
                b';' | b'|' | b'&' | b'(' | b'`' | b'{' | b'}' | b'!' => {
                    let n = rest.bytes().take_while(|&b| b == c).count();
                    escape_into(out, &rest[..n]);
                    // `2>&1` sends one output to another; elsewhere, these start a new command.
                    if !(c == b'&' && line[..i].ends_with(['>', '<'])) {
                        next = Next::Command;
                    }
                    n
                }
                b'<' | b'>' => {
                    escape_into(out, &rest[..1]);
                    1
                }
                _ => self.word(rest, &mut next, out),
            };
            i += n;
        }
        self.continued = line.ends_with('\\');
        if self.quote.is_none() {
            self.heredoc = self.pending.take();
        }
    }

    /// Writes the shell word that starts `rest`, coloured by where it stands: returns its length.
    fn word(&mut self, rest: &str, next: &mut Next, out: &mut String) -> usize {
        let n = rest.find(|c: char| c.is_ascii_whitespace() || ";|&<>()'\"`$".contains(c)).unwrap_or(rest.len()).max(1);
        let word = &rest[..n];
        // An assignment, `NAME=value`, before a command or after `export`, with its value.
        if let Some(eq) = word.find('=')
            && matches!(*next, Next::Command | Next::Assignments)
            && eq > 0
            && ident_len(word, false) == eq
        {
            span(out, Kind::Meta, &word[..eq]);
            escape_into(out, "=");
            let value = &rest[eq + 1..];
            let len = match value.as_bytes().first() {
                Some(b'"') => shell_double(value, 1, out).unwrap_or_else(|| {
                    self.quote = Some(b'"');
                    value.len()
                }),
                Some(b'\'') => {
                    let end = value[1..].find('\'').map(|at| at + 2);
                    span(out, Kind::String, &value[..end.unwrap_or(value.len())]);
                    if end.is_none() {
                        self.quote = Some(b'\'');
                    }
                    end.unwrap_or(value.len())
                }
                _ => {
                    let len =
                        value.find(|c: char| c.is_ascii_whitespace() || ";|&<>()'\"`$".contains(c)).unwrap_or(value.len());
                    escape_into(out, &value[..len]);
                    len
                }
            };
            return eq + 1 + len;
        }
        // A pattern of a `case`: `start|stop)`, `*)`.
        if *next == Next::Command
            && self.cases > 0
            && word != "esac"
            && let Some(close) = rest.find(')')
            && !rest[..close].contains(|c: char| c.is_ascii_whitespace() || c == '(')
        {
            escape_into(out, &rest[..close]);
            return close;
        }
        let kind = match *next {
            Next::Command if listed(SHELL_KEYWORDS, word) => {
                match word {
                    "case" => self.cases += 1,
                    "esac" => self.cases = self.cases.saturating_sub(1),
                    _ => {}
                }
                *next = match word {
                    "for" | "select" | "case" => Next::Name,
                    "function" => Next::Function,
                    "fi" | "done" | "esac" => Next::Argument,
                    _ => Next::Command,
                };
                Some(Kind::Keyword)
            }
            Next::Command => {
                *next = if matches!(word, "export" | "local" | "declare" | "readonly" | "typeset") {
                    Next::Assignments
                } else {
                    Next::Argument
                };
                Some(Kind::Function)
            }
            Next::Name => {
                *next = Next::In;
                None
            }
            Next::In if word == "in" => {
                *next = Next::Argument;
                Some(Kind::Keyword)
            }
            Next::Function => {
                *next = Next::Argument;
                Some(Kind::Function)
            }
            Next::In | Next::Argument | Next::Assignments => None,
        };
        put(out, kind, word);
        n
    }
}

/// Writes a double-quoted shell string from `start` in `s` (just inside its opening quote), with its variables marked:
/// returns where it ends in `s`, after its closing quote, or `None` if it goes on to the next line.
fn shell_double(s: &str, start: usize, out: &mut String) -> Option<usize> {
    let b = s.as_bytes();
    let mut from = 0;
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => {
                span(out, Kind::String, &s[from..=i]);
                return Some(i + 1);
            }
            b'$' if variable_len(&s[i..]) > 1 => {
                span(out, Kind::String, &s[from..i]);
                let n = variable_len(&s[i..]);
                span(out, Kind::Meta, &s[i..i + n]);
                i += n;
                from = i;
            }
            _ => i += 1,
        }
    }
    span(out, Kind::String, &s[from..]);
    None
}

/// The length of the shell variable that starts `s` at its `$` (`$HOME`, `${name:-x}`, `$1`, `$?`); 1 if none does.
fn variable_len(s: &str) -> usize {
    let rest = &s[1..];
    if rest.starts_with('{') {
        return rest.find('}').map_or(s.len(), |end| end + 2);
    }
    match rest.as_bytes().first() {
        Some(c) if c.is_ascii_digit() || b"@*#?$!-".contains(c) => 2,
        _ => 1 + ident_len(rest, false),
    }
}

/// Reads a here-document's start at `<<` (`<<EOF`, `<<-'END'`): its length, and its end word with whether the end may
/// be indented with tabs.
fn heredoc_start(s: &str) -> (usize, Option<(String, bool)>) {
    let mut i = 2;
    let tabs = s[i..].starts_with('-');
    if tabs {
        i += 1;
    }
    i += space_len(&s[i..]);
    let quote = s[i..].chars().next().filter(|c| *c == '\'' || *c == '"');
    let start = i + quote.map_or(0, char::len_utf8);
    let len = s[start..].find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).unwrap_or(s.len() - start);
    if len == 0 {
        return (2, None);
    }
    let mut end = start + len;
    if let Some(q) = quote {
        if !s[end..].starts_with(q) {
            return (2, None);
        }
        end += 1;
    }
    (end, Some((s[start..start + len].to_owned(), tabs)))
}

// ---------------------------------------------------------------------------------------------------------------------
// TOML.
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Toml {
    /// A long string that goes on from the last line.
    open: Option<Close>,
    /// The arrays and inline tables open, by their opening bracket.
    nesting: Vec<u8>,
}

impl Toml {
    fn line(&mut self, line: &str, out: &mut String) {
        let mut i;
        if let Some(close) = self.open {
            let end = string_end(line, close);
            i = end.unwrap_or(line.len());
            span(out, Kind::String, &line[..i]);
            if end.is_none() {
                return;
            }
            self.open = None;
        } else {
            i = space_len(line);
            escape_into(out, &line[..i]);
            if self.nesting.is_empty() && line[i..].starts_with('[') {
                // A table's header: `[package]`, `[[bin]]`.
                let closing = if line[i..].starts_with("[[") { "]]" } else { "]" };
                let n = line[i..].find(closing).map_or(line.len() - i, |end| end + closing.len());
                span(out, Kind::Type, &line[i..i + n]);
                i += n;
            } else if self.nesting.is_empty() {
                i += toml_key(&line[i..], out);
            }
        }
        while i < line.len() {
            let rest = &line[i..];
            let c = rest.as_bytes()[0];
            let n = match c {
                _ if c.is_ascii_whitespace() => {
                    let n = space_len(rest);
                    escape_into(out, &rest[..n]);
                    n
                }
                b'#' => {
                    span(out, Kind::Comment, rest);
                    rest.len()
                }
                b'"' | b'\'' => {
                    let triple = rest.len() >= 3 && rest.as_bytes()[1] == c && rest.as_bytes()[2] == c;
                    let close = match (triple, c) {
                        (true, _) => Close::triple(c, c == b'"'),
                        (false, b'"') => Close::quote(c),
                        _ => Close::literal(c),
                    };
                    let opening = if triple { 3 } else { 1 };
                    let end = string_end(&rest[opening..], close).map(|end| opening + end);
                    let n = end.unwrap_or(rest.len());
                    span(out, Kind::String, &rest[..n]);
                    if end.is_none() && triple {
                        self.open = Some(close);
                    }
                    n
                }
                b'[' | b'{' => {
                    escape_into(out, &rest[..1]);
                    self.nesting.push(c);
                    if c == b'{' { 1 + toml_key(&rest[1..], out) } else { 1 }
                }
                b']' | b'}' => {
                    escape_into(out, &rest[..1]);
                    self.nesting.pop();
                    1
                }
                b',' => {
                    escape_into(out, ",");
                    if self.nesting.last() == Some(&b'{') { 1 + toml_key(&rest[1..], out) } else { 1 }
                }
                _ if c.is_ascii_digit() || (matches!(c, b'+' | b'-') && rest.len() > 1) => {
                    // Numbers and dates: `1_000`, `-3.5e2`, `0xff`, `1979-05-27T07:32:00Z`.
                    let n = 1 + rest[1..]
                        .find(|c: char| !(c.is_ascii_alphanumeric() || "_.:+-".contains(c)))
                        .unwrap_or(rest.len() - 1);
                    span(out, Kind::Number, &rest[..n]);
                    n
                }
                _ => {
                    let n = ident_len(rest, false);
                    if n == 0 {
                        let n = char_len(rest);
                        escape_into(out, &rest[..n]);
                        n
                    } else {
                        let word = &rest[..n];
                        put(out, matches!(word, "true" | "false" | "inf" | "nan").then_some(Kind::Number), word);
                        n
                    }
                }
            };
            i += n;
        }
    }
}

/// Writes the key (`name`, `a.b`, `"quoted key"`) that starts `s` up to its `=`, if one does: returns its length, or 0.
fn toml_key(s: &str, out: &mut String) -> usize {
    // First read it, then write it.
    let b = s.as_bytes();
    let mut parts = Vec::new();
    let mut i = space_len(s);
    loop {
        let start = i;
        match b.get(i) {
            Some(&q @ (b'"' | b'\'')) => {
                let close = if q == b'"' { Close::quote(q) } else { Close::literal(q) };
                let Some(end) = string_end(&s[i + 1..], close) else { return 0 };
                i += 1 + end;
            }
            Some(_) => {
                let n = s[i..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(s.len() - i);
                if n == 0 {
                    return 0;
                }
                i += n;
            }
            None => return 0,
        }
        parts.push((start, i));
        i += space_len(&s[i..]);
        match b.get(i) {
            Some(b'.') => i += 1 + space_len(&s[i + 1..]),
            Some(b'=') if b.get(i + 1) != Some(&b'=') => break,
            _ => return 0,
        }
    }
    let mut from = 0;
    for (start, end) in parts {
        escape_into(out, &s[from..start]);
        span(out, Kind::Property, &s[start..end]);
        from = end;
    }
    escape_into(out, &s[from..i]);
    i
}

// ---------------------------------------------------------------------------------------------------------------------
// YAML.
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Yaml {
    /// A block scalar's lines (`key: |`) are those indented deeper than this.
    block: Option<usize>,
    /// A quoted string that goes on from the last line.
    quote: Option<u8>,
}

impl Yaml {
    fn line(&mut self, line: &str, out: &mut String) {
        let indent = line.len() - line.trim_start().len();
        if let Some(parent) = self.block {
            if line.trim().is_empty() || indent > parent {
                span(out, Kind::String, line);
                return;
            }
            self.block = None;
        }
        let mut i = 0;
        if let Some(quote) = self.quote.take() {
            let close = if quote == b'"' { Close::quote(quote) } else { Close::literal(quote) };
            match string_end(line, close) {
                Some(end) => {
                    span(out, Kind::String, &line[..end]);
                    i = end;
                }
                None => {
                    span(out, Kind::String, line);
                    self.quote = Some(quote);
                    return;
                }
            }
        } else if (line.starts_with("---") || line.starts_with("..."))
            && (line.len() == 3 || line[3..].starts_with(char::is_whitespace))
        {
            // A document's start or end.
            span(out, Kind::Meta, &line[..3]);
            i = 3;
        }
        // What a block scalar starting on this line is indented under: the key's column, else the item's.
        let mut column = indent;
        loop {
            let n = space_len(&line[i..]);
            escape_into(out, &line[i..i + n]);
            i += n;
            let rest = &line[i..];
            if rest == "-" || rest.starts_with("- ") || rest.starts_with("? ") {
                column = i;
                escape_into(out, &rest[..1]);
                i += 1;
                continue;
            }
            break;
        }
        let rest = &line[i..];
        if rest.starts_with('#') {
            span(out, Kind::Comment, rest);
            return;
        }
        if let Some(n) = yaml_key(rest) {
            column = i;
            span(out, Kind::Property, &rest[..n]);
            escape_into(out, ":");
            i += n + 1;
        }
        self.value(line, i, column, out);
    }

    /// Writes a value, from `i` to the line's end.
    fn value(&mut self, line: &str, mut i: usize, column: usize, out: &mut String) {
        while i < line.len() {
            let rest = &line[i..];
            let c = rest.as_bytes()[0];
            let n = match c {
                _ if c.is_ascii_whitespace() => {
                    let n = space_len(rest);
                    escape_into(out, &rest[..n]);
                    n
                }
                b'#' => {
                    span(out, Kind::Comment, rest);
                    rest.len()
                }
                // A block scalar: `|`, `>-`, `|2`.
                b'|' | b'>' if block_indicator_len(rest) > 0 => {
                    let n = block_indicator_len(rest);
                    span(out, Kind::Meta, &rest[..n]);
                    self.block = Some(column);
                    n
                }
                // An anchor, an alias or a tag: `&base`, `*base`, `!!str`.
                b'&' | b'*' | b'!' => {
                    let n = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    span(out, Kind::Meta, &rest[..n]);
                    n
                }
                b'"' | b'\'' => {
                    let close = if c == b'"' { Close::quote(c) } else { Close::literal(c) };
                    let end = string_end(&rest[1..], close).map(|end| end + 1);
                    let n = end.unwrap_or(rest.len());
                    span(out, Kind::String, &rest[..n]);
                    if end.is_none() {
                        self.quote = Some(c);
                    }
                    n
                }
                b'[' | b'{' => {
                    flow(rest, out);
                    rest.len()
                }
                _ => {
                    // A plain scalar, to a comment or the line's end.
                    let n = rest.find(" #").unwrap_or(rest.len()).max(char_len(rest));
                    let text = rest[..n].trim_end_matches(|c: char| c.is_ascii_whitespace());
                    let kind = if yaml_constant(text) { Kind::Number } else { Kind::String };
                    span(out, kind, text);
                    text.len()
                }
            };
            i += n;
        }
    }
}

/// The length of the block scalar's indicator that starts `s` (`|`, `>-`, `|2+`), if all that follows it on the line is
/// a comment; else 0.
fn block_indicator_len(s: &str) -> usize {
    let n = 1 + s[1..].bytes().take(2).take_while(|c| matches!(c, b'-' | b'+') || c.is_ascii_digit()).count();
    let after = s[n..].trim_start();
    if after.is_empty() || (after.starts_with('#') && s[n..].starts_with(char::is_whitespace)) { n } else { 0 }
}

/// The length of the key that starts `s` (`name`, `"a key"`), before its `:` and a space or the line's end.
fn yaml_key(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let end = match b.first()? {
        &q @ (b'"' | b'\'') => {
            let close = if q == b'"' { Close::quote(q) } else { Close::literal(q) };
            1 + string_end(&s[1..], close)?
        }
        c if b"-?:,[]{}#&*!|>%@`".contains(c) => return None,
        _ => s.find(": ").or_else(|| s.strip_suffix(':').map(str::len))?,
    };
    let rest = &s[end..];
    (rest.starts_with(':') && (rest.len() == 1 || rest[1..].starts_with(char::is_whitespace))).then_some(end)
}

/// Whether a plain YAML scalar is a number or a constant (`42`, `-1.5e3`, `0x1f`, `.inf`, `true`, `null`, `~`).
fn yaml_constant(text: &str) -> bool {
    if matches!(
        text,
        "true" | "false" | "True" | "False" | "TRUE" | "FALSE" | "null" | "Null" | "NULL" | "~" | ".inf" | "-.inf" | ".nan"
    ) {
        return true;
    }
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    digits.starts_with(|c: char| c.is_ascii_digit()) && number_len(digits) == digits.len()
}

/// Writes a flow collection (`[a, b]`, `{ key: value }`) to the line's end.
fn flow(s: &str, out: &mut String) {
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let c = rest.as_bytes()[0];
        let n = match c {
            b'"' | b'\'' => {
                let close = if c == b'"' { Close::quote(c) } else { Close::literal(c) };
                let n = string_end(&rest[1..], close).map_or(rest.len(), |end| end + 1);
                let key = rest[n..].starts_with(':');
                span(out, if key { Kind::Property } else { Kind::String }, &rest[..n]);
                n
            }
            b'#' if s[..i].ends_with(char::is_whitespace) => {
                span(out, Kind::Comment, rest);
                rest.len()
            }
            _ if c.is_ascii_whitespace() || b"[]{},:".contains(&c) => {
                escape_into(out, &rest[..1]);
                1
            }
            _ => {
                let n = rest.find(|c: char| c.is_whitespace() || "[]{},".contains(c) || c == ':').unwrap_or(rest.len());
                let n = n.max(char_len(rest));
                let word = &rest[..n];
                let kind = if rest[n..].starts_with(':') {
                    Kind::Property
                } else if yaml_constant(word) {
                    Kind::Number
                } else {
                    Kind::String
                };
                span(out, kind, word);
                n
            }
        };
        i += n;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// CSS.
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Css {
    /// Whether a comment goes on from the last line.
    comment: bool,
    /// How many blocks are open.
    depth: u32,
    /// Whether this statement is a rule's selector (or an at-rule's prelude), not a declaration.
    selector: bool,
    /// Whether this declaration is past its `:`, in its value.
    value: bool,
    /// Whether a statement starts here, so what it is must be found.
    fresh: bool,
}

impl Css {
    fn line(&mut self, line: &str, out: &mut String) {
        let mut i = 0;
        if self.comment {
            let end = line.find("*/").map(|at| at + 2);
            i = end.unwrap_or(line.len());
            span(out, Kind::Comment, &line[..i]);
            if end.is_none() {
                return;
            }
            self.comment = false;
        }
        if self.depth == 0 {
            self.selector = true;
        }
        while i < line.len() {
            let rest = &line[i..];
            let c = rest.as_bytes()[0];
            if c.is_ascii_whitespace() {
                let n = space_len(rest);
                escape_into(out, &rest[..n]);
                i += n;
                continue;
            }
            if let Some(inside) = rest.strip_prefix("/*") {
                let end = inside.find("*/").map(|at| at + 4);
                let n = end.unwrap_or(rest.len());
                span(out, Kind::Comment, &rest[..n]);
                self.comment = end.is_none();
                i += n;
                continue;
            }
            if self.fresh {
                // A statement inside a block is a nested rule if a `{` comes before its end, or if its line ends with a
                // comma, between the selectors of a list.
                self.selector = self.depth == 0
                    || rest.find(['{', ';', '}']).map_or(rest.trim_end().ends_with(','), |at| rest.as_bytes()[at] == b'{');
                self.fresh = false;
            }
            let n = match c {
                b'{' => {
                    self.depth += 1;
                    self.selector = false;
                    self.value = false;
                    self.fresh = true;
                    escape_into(out, "{");
                    1
                }
                b'}' => {
                    self.depth = self.depth.saturating_sub(1);
                    self.value = false;
                    self.fresh = true;
                    escape_into(out, "}");
                    1
                }
                b';' => {
                    self.value = false;
                    self.fresh = true;
                    escape_into(out, ";");
                    1
                }
                b'"' | b'\'' => {
                    let n = string_end(&rest[1..], Close::quote(c)).map_or(rest.len(), |end| end + 1);
                    span(out, Kind::String, &rest[..n]);
                    n
                }
                b'@' => {
                    let n = 1 + css_ident_len(&rest[1..]);
                    span(out, Kind::Keyword, &rest[..n]);
                    self.selector = true;
                    n
                }
                _ if self.selector => self.selector_token(rest, out),
                b':' if !self.value => {
                    self.value = true;
                    escape_into(out, ":");
                    1
                }
                _ if self.value => value_token(rest, out),
                _ => {
                    let n = css_ident_len(rest);
                    if n > 0 {
                        span(out, Kind::Property, &rest[..n]);
                        n
                    } else {
                        let n = char_len(rest);
                        escape_into(out, &rest[..n]);
                        n
                    }
                }
            };
            i += n;
        }
    }

    /// Writes a token of a selector or an at-rule's prelude: returns its length.
    fn selector_token(&self, rest: &str, out: &mut String) -> usize {
        let c = rest.as_bytes()[0];
        match c {
            // A class or an id: `.note`, `#main`.
            b'.' | b'#' if css_ident_len(&rest[1..]) > 0 => {
                let n = 1 + css_ident_len(&rest[1..]);
                span(out, Kind::Type, &rest[..n]);
                n
            }
            // A pseudo-class or a pseudo-element: `:hover`, `::before`.
            b':' => {
                let colons = if rest.starts_with("::") { 2 } else { 1 };
                let n = colons + css_ident_len(&rest[colons..]);
                put(out, (n > colons).then_some(Kind::Meta), &rest[..n]);
                n
            }
            b'[' => {
                escape_into(out, "[");
                let n = css_ident_len(&rest[1..]);
                span(out, Kind::Property, &rest[1..1 + n]);
                1 + n
            }
            // In an at-rule's prelude: `(min-width: 40rem)`.
            b'(' => {
                let close = rest.find(')').map_or(rest.len(), |at| at + 1);
                let inner = &rest[..close];
                let mut i = 0;
                while i < inner.len() {
                    let part = &inner[i..];
                    let n = css_ident_len(part);
                    if n > 0 && part[n..].trim_start().starts_with(':') {
                        span(out, Kind::Property, &part[..n]);
                        i += n;
                    } else if part.starts_with(|c: char| c.is_ascii_digit()) {
                        i += value_token(part, out);
                    } else {
                        let n = n.max(char_len(part));
                        escape_into(out, &part[..n]);
                        i += n;
                    }
                }
                close
            }
            _ if c.is_ascii_digit() => value_token(rest, out),
            _ => {
                let n = css_ident_len(rest);
                if n > 0 {
                    span(out, Kind::Keyword, &rest[..n]);
                    n
                } else {
                    let n = char_len(rest);
                    escape_into(out, &rest[..n]);
                    n
                }
            }
        }
    }
}

/// The length of the CSS name that starts `s` (`color`, `--gap`, `-webkit-mask`).
fn css_ident_len(s: &str) -> usize {
    let dashes = s.bytes().take_while(|&b| b == b'-').count().min(2);
    let n = ident_len(&s[dashes..], false);
    if n == 0 {
        return 0;
    }
    let mut end = dashes + n;
    while s[end..].starts_with('-') {
        end += 1 + ident_len(&s[end + 1..], false);
    }
    end
}

/// Writes a token of a declaration's value: returns its length.
fn value_token(rest: &str, out: &mut String) -> usize {
    let c = rest.as_bytes()[0];
    let starts_number = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_digit()) || (s.starts_with('.') && s[1..].starts_with(|c: char| c.is_ascii_digit()))
    };
    match c {
        _ if starts_number(rest) || (c == b'-' && starts_number(&rest[1..])) => {
            let sign = usize::from(c == b'-');
            let body = &rest[sign..];
            let digits = body.strip_prefix('.').map_or_else(|| number_len(body), |fraction| 1 + number_len(fraction));
            let unit = usize::from(body[digits..].starts_with('%'));
            let n = sign + digits + unit;
            span(out, Kind::Number, &rest[..n]);
            n
        }
        // A colour: `#c4683f`.
        b'#' => {
            let n = 1 + rest[1..].bytes().take_while(u8::is_ascii_alphanumeric).count();
            span(out, Kind::Number, &rest[..n]);
            n
        }
        b'!' => {
            let n = 1 + ident_len(&rest[1..], false);
            put(out, (n > 1).then_some(Kind::Keyword), &rest[..n]);
            n
        }
        b'"' | b'\'' => {
            let n = string_end(&rest[1..], Close::quote(c)).map_or(rest.len(), |end| end + 1);
            span(out, Kind::String, &rest[..n]);
            n
        }
        _ => {
            let n = css_ident_len(rest);
            if n == 0 {
                let n = char_len(rest);
                escape_into(out, &rest[..n]);
                return n;
            }
            let word = &rest[..n];
            if rest[n..].starts_with('(') {
                span(out, Kind::Function, word);
                // What `url(…)` holds, unquoted, is a string.
                if word.eq_ignore_ascii_case("url") && !rest[n + 1..].starts_with(['"', '\'']) {
                    let close = rest[n..].find(')').map_or(rest.len(), |at| n + at);
                    escape_into(out, "(");
                    span(out, Kind::String, &rest[n + 1..close]);
                    return close;
                }
            } else {
                put(out, word.starts_with("--").then_some(Kind::Property), word);
            }
            n
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// HTML and XML.
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Html {
    mode: HtmlMode,
}

/// Where an HTML text is, between lines.
#[derive(Default)]
enum HtmlMode {
    #[default]
    Text,
    Comment,
    /// Inside a tag, before its `>`: what it opens, and the quote of an attribute's value that goes on.
    Tag(Inner, Option<u8>),
    /// Inside a `<script>` or a `<style>`, read by the lexer of its language.
    Inside(Inner, Box<Highlighter>),
}

/// What a tag opens.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Inner {
    Nothing,
    Script,
    Style,
}

impl Html {
    fn line(&mut self, line: &str, out: &mut String) {
        let mut i = 0;
        while i < line.len() {
            let rest = &line[i..];
            let n = match &mut self.mode {
                HtmlMode::Comment => {
                    let end = rest.find("-->").map(|at| at + 3);
                    let n = end.unwrap_or(rest.len());
                    span(out, Kind::Comment, &rest[..n]);
                    if end.is_some() {
                        self.mode = HtmlMode::Text;
                    }
                    n
                }
                HtmlMode::Inside(inner, lexer) => {
                    let end_tag = if *inner == Inner::Script { "</script" } else { "</style" };
                    match rest.to_ascii_lowercase().find(end_tag) {
                        Some(at) => {
                            if at > 0 {
                                lexer.line(&rest[..at], out);
                            }
                            self.mode = HtmlMode::Text;
                            at
                        }
                        None => {
                            lexer.line(rest, out);
                            rest.len()
                        }
                    }
                }
                HtmlMode::Tag(inner, quote) => {
                    let inner = *inner;
                    match quote.take() {
                        Some(q) => {
                            let end = rest.find(char::from(q)).map(|at| at + 1);
                            let n = end.unwrap_or(rest.len());
                            span(out, Kind::String, &rest[..n]);
                            if end.is_none() {
                                *quote = Some(q);
                            }
                            n
                        }
                        None => self.tag_token(rest, inner, out),
                    }
                }
                HtmlMode::Text => self.text_token(rest, out),
            };
            i += n;
        }
    }

    /// Writes a token of text, between tags: returns its length.
    fn text_token(&mut self, rest: &str, out: &mut String) -> usize {
        if rest.starts_with("<!--") {
            self.mode = HtmlMode::Comment;
            span(out, Kind::Comment, "<!--");
            return 4;
        }
        // A declaration or an instruction: `<!doctype html>`, `<?xml …?>`.
        if rest.starts_with("<!") || rest.starts_with("<?") {
            let n = rest.find('>').map_or(rest.len(), |at| at + 1);
            span(out, Kind::Meta, &rest[..n]);
            return n;
        }
        if let Some(tag) = rest.strip_prefix('<') {
            let slash = usize::from(tag.starts_with('/'));
            let name = tag_name_len(&rest[1 + slash..]);
            if name > 0 {
                escape_into(out, &rest[..1 + slash]);
                let tag = &rest[1 + slash..1 + slash + name];
                span(out, Kind::Keyword, tag);
                let inner = match tag.to_ascii_lowercase().as_str() {
                    _ if slash == 1 => Inner::Nothing,
                    "script" => Inner::Script,
                    "style" => Inner::Style,
                    _ => Inner::Nothing,
                };
                self.mode = HtmlMode::Tag(inner, None);
                return 1 + slash + name;
            }
        }
        // An entity: `&amp;`, `&#39;`.
        if let Some(entity) = rest.strip_prefix('&') {
            let n = entity.find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).map_or(0, |at| at + 1);
            if n > 1 && n <= 32 && rest[n..].starts_with(';') {
                span(out, Kind::Meta, &rest[..=n]);
                return n + 1;
            }
        }
        let first = char_len(rest);
        let n = rest[first..].find(['<', '&']).map_or(rest.len(), |at| at + first);
        escape_into(out, &rest[..n]);
        n
    }

    /// Writes a token inside a tag: returns its length.
    fn tag_token(&mut self, rest: &str, inner: Inner, out: &mut String) -> usize {
        let c = rest.as_bytes()[0];
        match c {
            _ if c.is_ascii_whitespace() => {
                let n = space_len(rest);
                escape_into(out, &rest[..n]);
                n
            }
            b'>' => {
                escape_into(out, ">");
                self.mode = match inner {
                    Inner::Script => HtmlMode::Inside(inner, Box::new(Highlighter::new(Lang::JavaScript))),
                    Inner::Style => HtmlMode::Inside(inner, Box::new(Highlighter::new(Lang::Css))),
                    Inner::Nothing => HtmlMode::Text,
                };
                1
            }
            b'/' if rest.starts_with("/>") => {
                escape_into(out, "/>");
                self.mode = HtmlMode::Text;
                2
            }
            b'?' if rest.starts_with("?>") => {
                escape_into(out, "?>");
                self.mode = HtmlMode::Text;
                2
            }
            b'"' | b'\'' => {
                let end = rest[1..].find(char::from(c)).map(|at| at + 2);
                let n = end.unwrap_or(rest.len());
                span(out, Kind::String, &rest[..n]);
                if end.is_none() {
                    self.mode = HtmlMode::Tag(inner, Some(c));
                }
                n
            }
            b'=' => {
                escape_into(out, "=");
                // An unquoted value.
                let value = &rest[1..];
                if value.starts_with(|c: char| !(c.is_whitespace() || c == '"' || c == '\'' || c == '>')) {
                    let n = value.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(value.len());
                    span(out, Kind::String, &value[..n]);
                    return 1 + n;
                }
                1
            }
            _ => {
                let n = rest.find(|c: char| c.is_whitespace() || "\"'>/=".contains(c)).unwrap_or(rest.len());
                let n = n.max(char_len(rest));
                span(out, Kind::Property, &rest[..n]);
                n
            }
        }
    }
}

/// The length of the tag name that starts `s` (`div`, `svg:path`, `my-element`).
fn tag_name_len(s: &str) -> usize {
    if !s.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return 0;
    }
    s.find(|c: char| !(c.is_ascii_alphanumeric() || "-_:.".contains(c))).unwrap_or(s.len())
}

// ---------------------------------------------------------------------------------------------------------------------
// Markdown.
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Markdown {
    /// The fenced code block open: its fence's character and length, and the lexer of its language if it is known.
    fence: Option<(u8, usize, Option<Box<Highlighter>>)>,
}

impl Markdown {
    fn line(&mut self, line: &str, out: &mut String) {
        let indent = line.len() - line.trim_start_matches(' ').len();
        let rest = &line[indent..];
        if let Some((mark, len, lexer)) = &mut self.fence {
            let run = rest.bytes().take_while(|b| *b == *mark).count();
            if indent < 4 && run >= *len && rest[run..].trim().is_empty() {
                escape_into(out, &line[..indent]);
                span(out, Kind::Meta, rest);
                self.fence = None;
            } else {
                match lexer {
                    Some(lexer) => lexer.line(line, out),
                    None => span(out, Kind::String, line),
                }
            }
            return;
        }
        escape_into(out, &line[..indent.min(3)]);
        let rest = &line[indent.min(3)..];
        if indent < 4 {
            // A fence opens a code block: ```rust.
            let mark = rest.as_bytes().first().copied().filter(|c| *c == b'`' || *c == b'~');
            if let Some(mark) = mark {
                let run = rest.bytes().take_while(|&b| b == mark).count();
                let info = &rest[run..];
                if run >= 3 && !(mark == b'`' && info.contains('`')) {
                    span(out, Kind::Meta, rest);
                    let lexer = Lang::from_tag(info.trim()).map(|lang| Box::new(Highlighter::new(lang)));
                    self.fence = Some((mark, run, lexer));
                    return;
                }
            }
            let hashes = rest.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&hashes) && (rest.len() == hashes || rest[hashes..].starts_with([' ', '\t'])) {
                span(out, Kind::Heading, rest);
                return;
            }
            // A thematic break, or a heading's underline: `---`, `***`, `===`.
            let marks: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
            if marks.len() >= 3 && b"-*_=".iter().any(|&m| marks.bytes().all(|c| c == m)) {
                span(out, Kind::Meta, rest);
                return;
            }
        }
        let mut i = 0;
        // Quote marks, then a list's marker and a task's box.
        while rest[i..].starts_with('>') {
            let n = 1 + usize::from(rest[i + 1..].starts_with(' '));
            span(out, Kind::Meta, &rest[i..i + n]);
            i += n;
        }
        let marker = list_marker_len(&rest[i..]);
        if marker > 0 {
            span(out, Kind::Meta, &rest[i..i + marker]);
            i += marker;
            let task = &rest[i..];
            if ["[ ] ", "[x] ", "[X] "].iter().any(|t| task.starts_with(t)) {
                span(out, Kind::Meta, &task[..3]);
                i += 3;
            }
        }
        inline(&rest[i..], out);
    }
}

/// The length of the list marker that starts `s` with its space (`- `, `* `, `12. `), or 0.
fn list_marker_len(s: &str) -> usize {
    let b = s.as_bytes();
    let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    let n = match b.get(digits) {
        Some(b'.' | b')') if (1..=9).contains(&digits) => digits + 1,
        Some(b'-' | b'*' | b'+') if digits == 0 => 1,
        _ => return 0,
    };
    if b.get(n) == Some(&b' ') { n + 1 } else { 0 }
}

/// Writes a line of Markdown's text: its code, links, emphasis and inline HTML.
fn inline(s: &str, out: &mut String) {
    let b = s.as_bytes();
    let mut from = 0;
    let mut i = 0;
    while i < b.len() {
        let rest = &s[i..];
        let found = match b[i] {
            b'\\' => {
                i += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            b'`' => {
                let run = rest.bytes().take_while(|&c| c == b'`').count();
                let fence = &rest[..run];
                let close = rest[run..].match_indices(fence).find(|(at, _)| !rest[run + at + run..].starts_with('`'));
                close.map(|(at, _)| (vec![(Some(Kind::String), run + at + run)], run + at + run))
            }
            b'[' | b'!' if rest.starts_with('[') || rest.starts_with("![") => link(rest),
            // Inline HTML, a comment, or an address: `<br>`, `<!-- note -->`, `<https://example.com>`.
            b'<' => {
                let close = if rest.starts_with("<!--") { rest.find("-->").map(|at| at + 2) } else { rest.find('>') };
                close
                    .filter(|&at| at > 1 && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!'))
                    .map(|at| {
                        let inner = &rest[1..at];
                        let kind = if inner.starts_with("!--") {
                            Kind::Comment
                        } else if !inner.contains(char::is_whitespace) && (inner.contains("://") || inner.contains('@')) {
                            Kind::String
                        } else {
                            Kind::Keyword
                        };
                        (vec![(Some(kind), at + 1)], at + 1)
                    })
            }
            c @ (b'*' | b'_') => emphasis(s, i, c),
            _ => None,
        };
        match found {
            Some((parts, n)) => {
                escape_into(out, &s[from..i]);
                let mut at = i;
                for (kind, end) in parts {
                    put(out, kind, &s[at..i + end]);
                    at = i + end;
                }
                i += n;
                from = i;
            }
            None => i += char_len(rest),
        }
    }
    escape_into(out, &s[from..]);
}

/// A piece of Markdown's text: its parts, each its kind (none if plain) and where it ends, and its length.
type Piece = (Vec<(Option<Kind>, usize)>, usize);

/// A link that starts `s` (`[text](url)`, `![alt](src)`, `[text][ref]`).
fn link(s: &str) -> Option<Piece> {
    let open = if s.starts_with('!') { 2 } else { 1 };
    let close = open + s[open..].find(']')?;
    let after = &s[close + 1..];
    let end = match after.as_bytes().first() {
        Some(b'(') => ')',
        Some(b'[') => ']',
        _ => return None,
    };
    let target = close + 1 + after.find(end)?;
    Some((
        vec![(None, open), (Some(Kind::Function), close), (None, close + 2), (Some(Kind::String), target), (None, target + 1)],
        target + 1,
    ))
}

/// Emphasis that starts at `i` in `s` with `mark` (`**strong**`, `*emphasis*`, `_emphasis_`).
fn emphasis(s: &str, i: usize, mark: u8) -> Option<Piece> {
    let rest = &s[i..];
    let run = if rest.as_bytes().get(1) == Some(&mark) { 2 } else { 1 };
    let delimiter = &rest[..run];
    let inside = &rest[run..];
    // It opens before a word, and an underscore not inside one (`snake_case` stays as it is).
    if inside.starts_with(char::is_whitespace) || inside.is_empty() || inside.starts_with(char::from(mark)) {
        return None;
    }
    if mark == b'_' && s[..i].ends_with(char::is_alphanumeric) {
        return None;
    }
    let close = inside.match_indices(delimiter).find(|&(at, _)| {
        at > 0
            && !inside[..at].ends_with(char::is_whitespace)
            && !inside[at + run..].starts_with(char::from(mark))
            && !(mark == b'_' && inside[at + run..].starts_with(char::is_alphanumeric))
    })?;
    let n = run + close.0 + run;
    Some((vec![(Some(if run == 2 { Kind::Strong } else { Kind::Emphasis }), n)], n))
}

// ---------------------------------------------------------------------------------------------------------------------
// Diffs.
// ---------------------------------------------------------------------------------------------------------------------

/// Writes a line of a diff: its header, a hunk's head, a line added or removed.
fn diff_line(line: &str, out: &mut String) {
    let kind = if ["+++ ", "--- ", "diff ", "index ", "@@", "new file", "deleted file", "similarity ", "rename "]
        .iter()
        .any(|head| line.starts_with(head))
    {
        Some(Kind::Meta)
    } else if line.starts_with('+') {
        Some(Kind::Added)
    } else if line.starts_with('-') {
        Some(Kind::Removed)
    } else {
        None
    };
    put(out, kind, line);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text an HTML of spans shows: its own tags taken off, its characters read back.
    fn text_of(html: &str) -> String {
        let mut text = String::new();
        let mut rest = html;
        while let Some(at) = rest.find('<') {
            text.push_str(&rest[..at]);
            let end = rest[at..].find('>').expect("a tag closes") + at + 1;
            let tag = &rest[at..end];
            assert!(
                tag == "</span>"
                    || (tag.starts_with("<span class=\"hl-")
                        && tag[16..].trim_end_matches("\">").bytes().all(|b| b.is_ascii_lowercase())),
                "only its own spans are written, not {tag}"
            );
            rest = &rest[end..];
        }
        text.push_str(rest);
        text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
    }

    const ALL: &[Lang] = &[
        Lang::C,
        Lang::Cpp,
        Lang::Css,
        Lang::Diff,
        Lang::Html,
        Lang::JavaScript,
        Lang::Json,
        Lang::Markdown,
        Lang::Python,
        Lang::Rust,
        Lang::Shell,
        Lang::Toml,
        Lang::TypeScript,
        Lang::Wgsl,
        Lang::Yaml,
    ];

    /// Snippets that open what they don't close, hide markup in strings and comments, and mix scripts.
    const TRICKY: &[&str] = &[
        "<script>alert('x')</script> & \"quotes\" 'single' <b onclick=\"steal()\">",
        "let s = \"<img src=x onerror=alert(1)>\"; // </span><script>\n/* <!-- */ fn x() {}",
        "\"unclosed <tag>\n'also unclosed &amp;\n`template ${a < b}`\n",
        "r#\"raw <b>\"# b'<' '\\'' 'a' 'life <x>\n#[derive(\"<\")] x!(<>)",
        "\"\"\"doc <i>\nstill\"\"\" f'{x}<' # <comment>",
        "#include <stdio.h>\nint main() { return 0 < 1 > 2; }",
        "x = /<re>[/]/g.test(a) / 2 / 3; @Component <T>(a: T) => a",
        "cat <<EOF\n<html> $HOME ${x}\nEOF\necho \"$(<file)\" '<' # <c>\nfor i in a b; do x=$i; done",
        "[table.\"<k>\"]\nkey = \"\"\"<multi\nline>\"\"\"\ninline = { a = '<', b = [1, \"<\"] } # <c>",
        "key: \"<v>\"\nblock: |\n  <inside>\n  & more\nother: <plain> # <c>\n- &a *b !!str <x>\nflow: {a: \"<\", b: [<, >]}",
        ".a > b:hover::before { color: #fff; content: \"<\"; background: url(<x>) } @media (min-width: 1px) {}\n/* <",
        "<!DOCTYPE html>\n<div class=\"<x>\" data-a='&' hidden>\n<!-- <c>\n--> &amp; &lt;\n<style>a{b:\"<\"}</style><script>if (a < b) x()</script>\n<p\n  title=\"multi\nline\">",
        "# <h1>\n> quote <q>\n- [x] `<code>` **<b>** _<i>_ [<t>](<u>) <https://x> <!-- <c> -->\n```rust\nlet x = \"<\";\n```\n~~~\n<raw>\n~~~",
        "diff --git a/<x> b/<x>\n@@ -1 +1 @@\n-<old>\n+<new>\n <kept>",
        "@vertex fn main(@location(0) p: vec3f) -> @builtin(position) vec4<f32> { return vec4(p, 1.0); } // <",
        "{\"<key>\": [1, true, null, \"<v>\"]}",
        "\u{1F600} é ñ 字 \"\u{1F600}<\" '字' // 字 <\n\r\n\t<\u{a0}>",
        "",
        "\\",
        "'",
        "\"",
        "<",
        "&",
        "r#",
        "b'",
        "<<",
        "$",
        "${",
        "```",
        "<a",
        "<!--",
        "/*",
        "@",
        "#",
        "[",
        "-",
        "key: |",
    ];

    #[test]
    fn every_character_is_escaped_and_kept() {
        for &lang in ALL {
            for &code in TRICKY {
                let html = to_html(code, Some(lang));
                assert_eq!(text_of(&html), code, "{lang:?} keeps the text of {code:?}");
            }
        }
    }

    #[test]
    fn random_text_is_kept() {
        // Pieces that start and end what the lexers read, put together at random (the same each run).
        const PIECES: &[&str] = &[
            "\"",
            "'",
            "`",
            "\\",
            "/",
            "*",
            "#",
            "<",
            ">",
            "&",
            "$",
            "!",
            "@",
            "[",
            "]",
            "{",
            "}",
            "(",
            ")",
            "|",
            "-",
            ":",
            ";",
            "=",
            "\n",
            "\t",
            " ",
            "  ",
            "é",
            "字",
            "\u{a0}",
            "\u{1F600}",
            "r",
            "b",
            "f",
            "x",
            "0",
            "1.5e-3",
            "_",
            ".",
            ",",
            "fn",
            "let",
            "if",
            "do",
            "<script>",
            "</script>",
            "<style>",
            "</style>",
            "```",
            "```rust",
            "~~~",
            "<<EOF",
            "EOF",
            "<<-'X'",
            "r#\"",
            "\"#",
            "\"\"\"",
            "'''",
            "/*",
            "*/",
            "<!--",
            "-->",
            "key: ",
            "- ",
            "|",
            ">-",
            "[t]",
            "a = ",
            "${",
            "$(",
            "`x`",
            "**",
            "_",
            "[a](b)",
            "@@",
            "+",
            "\r",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..3000 {
            let len = next() % 24;
            #[allow(clippy::cast_possible_truncation)]
            let code: String = (0..len).map(|_| PIECES[(next() % PIECES.len() as u64) as usize]).collect();
            for &lang in ALL {
                assert_eq!(text_of(&to_html(&code, Some(lang))), code, "{lang:?} keeps the text of {code:?}");
            }
        }
    }

    #[test]
    fn plain_text_is_escaped() {
        assert_eq!(to_html("<b>&\"'</b>", None), "&lt;b&gt;&amp;&quot;&#39;&lt;/b&gt;");
    }

    #[test]
    fn lists_are_sorted() {
        for spec in [&RUST, &C, &CPP, &JAVASCRIPT, &TYPESCRIPT, &PYTHON, &WGSL, &JSON] {
            for list in [spec.keywords, spec.types, spec.constants, spec.function_words, spec.type_words] {
                assert!(list.windows(2).all(|w| w[0] < w[1]), "{list:?} is sorted");
            }
        }
        assert!(SHELL_KEYWORDS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn languages_are_found_by_tag_and_name() {
        assert_eq!(Lang::from_tag("rust"), Some(Lang::Rust));
        assert_eq!(Lang::from_tag("RS ignore"), Some(Lang::Rust));
        assert_eq!(Lang::from_tag("sh"), Some(Lang::Shell));
        assert_eq!(Lang::from_tag("tsx"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_tag("unknown"), None);
        assert_eq!(Lang::from_tag(""), None);
        assert_eq!(Lang::from_path("crates/web/src/main.rs"), Some(Lang::Rust));
        assert_eq!(Lang::from_path("Cargo.lock"), Some(Lang::Toml));
        assert_eq!(Lang::from_path("docs/README.MD"), Some(Lang::Markdown));
        assert_eq!(Lang::from_path("shader.wgsl"), Some(Lang::Wgsl));
        assert_eq!(Lang::from_path("LICENSE"), None);
    }

    /// The pieces of `kind` in `html`, in order.
    fn pieces(html: &str, kind: Kind) -> Vec<String> {
        let open = format!("<span class=\"{}\">", kind.class());
        html.match_indices(&open)
            .map(|(at, _)| {
                let inside = &html[at + open.len()..];
                text_of(&inside[..inside.find("</span>").unwrap()])
            })
            .collect()
    }

    #[test]
    fn rust_is_highlighted() {
        let html = to_html(
            "#[derive(Debug)]\npub fn main<'a>(x: &'a str) -> Option<u8> {\n    let n = 0x1F_u8; // done\n    println!(\"{n}\");\n    \
             x.len().checked_sub(1)?; 'c' /* a /* nested */ comment */ r#\"raw\"#; MAX\n}",
            Some(Lang::Rust),
        );
        assert_eq!(pieces(&html, Kind::Meta), ["#[derive(Debug)]", "'a", "'a", "println!"]);
        assert_eq!(pieces(&html, Kind::Keyword), ["pub", "fn", "let"]);
        assert_eq!(pieces(&html, Kind::Function), ["main", "len", "checked_sub"]);
        assert_eq!(pieces(&html, Kind::Type), ["str", "Option", "u8"]);
        assert_eq!(pieces(&html, Kind::Number), ["0x1F_u8", "1", "MAX"]);
        assert_eq!(pieces(&html, Kind::String), ["\"{n}\"", "'c'", "r#\"raw\"#"]);
        assert_eq!(pieces(&html, Kind::Comment), ["// done", "/* a /* nested */ comment */"]);
    }

    #[test]
    fn what_a_line_leaves_open_carries_on() {
        let html = to_html("/* one\ntwo */ x\n\"a\nb\" y", Some(Lang::Rust));
        assert_eq!(pieces(&html, Kind::Comment), ["/* one", "two */"]);
        assert_eq!(pieces(&html, Kind::String), ["\"a", "b\""]);
        let html = to_html("s = \"\"\"one\ntwo\"\"\"\nt = 'a\nb'", Some(Lang::Python));
        assert_eq!(pieces(&html, Kind::String), ["\"\"\"one", "two\"\"\"", "'a", "b'"]);
    }

    #[test]
    fn javascript_tells_regular_expressions_from_division() {
        let html = to_html("const r = /a\\/b[/]/g; x = a / b / c; return /x/", Some(Lang::JavaScript));
        assert_eq!(pieces(&html, Kind::String), ["/a\\/b[/]/g", "/x/"]);
    }

    #[test]
    fn shell_marks_commands_variables_and_here_documents() {
        let html = to_html(
            "FOO=1 cargo build --release | tee \"$HOME/log\" # note\nif [ -n \"$x\" ]; then echo ok; fi\ncat <<'END'\n$not\nEND",
            Some(Lang::Shell),
        );
        assert_eq!(pieces(&html, Kind::Function), ["cargo", "tee", "[", "echo", "cat"]);
        assert_eq!(pieces(&html, Kind::Keyword), ["if", "then", "fi"]);
        assert_eq!(pieces(&html, Kind::Meta), ["FOO", "$HOME", "$x", "'END'", "END"]);
        assert_eq!(pieces(&html, Kind::String), ["\"", "/log\"", "\"", "\"", "$not"]);
        assert_eq!(pieces(&html, Kind::Comment), ["# note"]);
    }

    #[test]
    fn data_languages_mark_their_keys() {
        let toml =
            to_html("[package]\nname = \"polybius\" # x\ndeps = [\n  \"a\",\n]\nt = { a = 1, b.c = true }", Some(Lang::Toml));
        assert_eq!(pieces(&toml, Kind::Type), ["[package]"]);
        assert_eq!(pieces(&toml, Kind::Property), ["name", "deps", "t", "a", "b", "c"]);
        assert_eq!(pieces(&toml, Kind::String), ["\"polybius\"", "\"a\""]);
        assert_eq!(pieces(&toml, Kind::Number), ["1", "true"]);
        let yaml =
            to_html("on:\n  push:\n    branches: [dev]\njobs:\n  - run: |\n      cargo test\n    if: true", Some(Lang::Yaml));
        assert_eq!(pieces(&yaml, Kind::Property), ["on", "push", "branches", "jobs", "run", "if"]);
        assert_eq!(pieces(&yaml, Kind::String), ["dev", "      cargo test"]);
        assert_eq!(pieces(&yaml, Kind::Number), ["true"]);
        let json = to_html("{\"a\": [1, \"b\", null]}", Some(Lang::Json));
        assert_eq!(pieces(&json, Kind::Property), ["\"a\""]);
        assert_eq!(pieces(&json, Kind::String), ["\"b\""]);
        assert_eq!(pieces(&json, Kind::Number), ["1", "null"]);
    }

    #[test]
    fn markup_is_highlighted() {
        let html = to_html("<a href=\"/x\" hidden>t &amp; u</a><style>p { color: red; }</style>", Some(Lang::Html));
        assert_eq!(pieces(&html, Kind::Keyword), ["a", "a", "style", "p", "style"]);
        assert_eq!(pieces(&html, Kind::Property), ["href", "hidden", "color"]);
        assert_eq!(pieces(&html, Kind::Meta), ["&amp;"]);
        let css = to_html(".note:hover { margin: -1.5rem 10%; color: var(--text) !important; }", Some(Lang::Css));
        assert_eq!(pieces(&css, Kind::Type), [".note"]);
        assert_eq!(pieces(&css, Kind::Meta), [":hover"]);
        assert_eq!(pieces(&css, Kind::Property), ["margin", "color", "--text"]);
        assert_eq!(pieces(&css, Kind::Number), ["-1.5rem", "10%"]);
        assert_eq!(pieces(&css, Kind::Function), ["var"]);
        let md = to_html("# Title\n- a `b` **c** [d](e)\n```toml\nk = 1\n```", Some(Lang::Markdown));
        assert_eq!(pieces(&md, Kind::Heading), ["# Title"]);
        assert_eq!(pieces(&md, Kind::Meta), ["- ", "```toml", "```"]);
        assert_eq!(pieces(&md, Kind::String), ["`b`", "e"]);
        assert_eq!(pieces(&md, Kind::Strong), ["**c**"]);
        assert_eq!(pieces(&md, Kind::Property), ["k"]);
    }
}
