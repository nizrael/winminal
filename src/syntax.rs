//! Colors for the text editor: simple rules that fit most configuration files
//! and scripts, not a full parser.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Plain,
    Comment,
    Text,
    Number,
    Word,
    /// The name before "=" or ":".
    Key,
    /// `[section]`, `<tag>`, `$variable`.
    Mark,
}

#[derive(Default)]
pub struct Language {
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static str,
    words: &'static [&'static str],
    keys: bool,
    sections: bool,
    tags: bool,
    variables: bool,
    /// Strings may go on in the next line.
    long_text: bool,
}

const SHELL: &[&str] = &["if", "then", "else", "elif", "fi", "for", "in", "do", "done", "while", "until", "case", "esac", "function", "return", "exit", "export", "local", "set", "unset", "source", "alias", "sudo", "echo", "cd", "exec", "trap", "shift", "read", "test"];
const PYTHON: &[&str] = &["and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "self", "True", "try", "while", "with", "yield"];
const CODE: &[&str] = &["abstract", "async", "await", "break", "bool", "boolean", "byte", "case", "catch", "char", "class", "const", "continue", "def", "default", "defer", "delete", "do", "double", "else", "end", "enum", "export", "extends", "extern", "false", "final", "finally", "float", "fn", "for", "foreach", "func", "function", "go", "goto", "if", "impl", "implements", "import", "in", "int", "interface", "let", "local", "long", "loop", "map", "match", "mod", "mut", "namespace", "new", "nil", "null", "package", "private", "protected", "pub", "public", "range", "require", "return", "select", "self", "short", "signed", "sizeof", "static", "string", "struct", "super", "switch", "template", "then", "this", "throw", "trait", "true", "try", "type", "typedef", "typename", "undefined", "union", "unsafe", "unsigned", "use", "using", "var", "virtual", "void", "volatile", "where", "while", "yield"];
const SQL: &[&str] = &["add", "all", "alter", "and", "as", "asc", "begin", "between", "by", "case", "column", "commit", "constraint", "create", "database", "default", "delete", "desc", "distinct", "drop", "else", "end", "exists", "foreign", "from", "grant", "group", "having", "if", "in", "index", "inner", "insert", "into", "is", "join", "key", "left", "like", "limit", "not", "null", "on", "or", "order", "outer", "primary", "references", "revoke", "right", "rollback", "select", "set", "table", "then", "to", "union", "unique", "update", "user", "using", "values", "view", "when", "where", "with"];
const VALUES: &[&str] = &["true", "false", "yes", "no", "on", "off", "null", "none"];
const DOCKER: &[&str] = &["FROM", "AS", "RUN", "CMD", "LABEL", "EXPOSE", "ENV", "ADD", "COPY", "ENTRYPOINT", "VOLUME", "USER", "WORKDIR", "ARG", "ONBUILD", "STOPSIGNAL", "HEALTHCHECK", "SHELL"];

pub fn language(name: &str, text: &str) -> Language {
    let name = name.to_lowercase();
    let end = name.rsplit_once('.').map_or("", |e| e.1);
    let first = text.lines().next().filter(|l| l.starts_with("#!")).unwrap_or("");
    let shell = || Language { line: &["#"], quotes: "\"'`", words: SHELL, variables: true, long_text: true, ..Default::default() };
    let code = |words| Language { line: &["//"], block: Some(("/*", "*/")), quotes: "\"'`", words, ..Default::default() };
    match end {
        _ if name.starts_with("dockerfile") || end == "dockerfile" => Language { words: DOCKER, ..shell() },
        _ if name == "makefile" || end == "mk" => Language { keys: true, ..shell() },
        "sh" | "bash" | "zsh" | "ksh" | "fish" => shell(),
        "py" | "pyw" => Language { line: &["#"], quotes: "\"'", words: PYTHON, ..Default::default() },
        "rb" | "pl" | "pm" | "r" | "tcl" => Language { line: &["#"], variables: true, ..code(CODE) },
        "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "java" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "go" | "rs" | "kt" | "swift" | "scala" | "dart" | "proto" | "groovy" => code(CODE),
        "php" => Language { line: &["//", "#"], variables: true, ..code(CODE) },
        "css" | "scss" | "less" => Language { keys: true, ..code(&[]) },
        "sql" => Language { line: &["--"], ..code(SQL) },
        "lua" => Language { line: &["--"], block: None, ..code(CODE) },
        "ps1" | "psm1" => Language { line: &["#"], block: Some(("<#", "#>")), variables: true, ..code(CODE) },
        "bat" | "cmd" => Language { line: &["rem ", "REM ", "::"], quotes: "\"", words: &["if", "else", "for", "in", "do", "set", "call", "goto", "echo", "exit", "not", "exist"], ..Default::default() },
        "xml" | "html" | "htm" | "svg" | "xhtml" | "vue" => Language { block: Some(("<!--", "-->")), quotes: "\"", tags: true, ..Default::default() },
        "json" | "json5" | "jsonc" => Language { line: &["//"], quotes: "\"", words: VALUES, keys: true, ..Default::default() },
        "md" | "txt" | "log" | "csv" | "tsv" => Language::default(),
        "yaml" | "yml" => Language { line: &["#"], quotes: "\"'", words: VALUES, keys: true, ..Default::default() },
        "tf" | "hcl" => Language { line: &["#", "//"], keys: true, ..code(CODE) },
        _ if first.contains("python") => Language { line: &["#"], quotes: "\"'", words: PYTHON, ..Default::default() },
        _ if !first.is_empty() || name.contains("bashrc") || name.contains("profile") => shell(),
        // Everything else on a server is most likely some kind of settings.
        _ => Language { line: &["#", ";"], quotes: "\"'", words: VALUES, keys: true, sections: true, variables: true, ..Default::default() },
    }
}

/// What is still open where a line begins.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Normal,
    Comment,
    Text(u8),
}

impl Language {
    /// Whether what a line looks like can depend on the ones above.
    pub fn goes_on(&self) -> bool {
        self.block.is_some() || self.long_text || self.quotes.contains('`')
    }
}

/// Splits the text into pieces: where each one ends, and what it is.
pub fn highlight(text: &str, l: &Language) -> Vec<(usize, Kind)> {
    pieces(text, l, State::Normal).0
}

/// The same for a part of a text, usually one line.
pub fn pieces(text: &str, l: &Language, state: State) -> (Vec<(usize, Kind)>, State) {
    let b = text.as_bytes();
    let mut out: Vec<(usize, Kind)> = vec![];
    let mut push = |end: usize, k: Kind| match out.last_mut() {
        Some(last) if last.1 == k => last.0 = end,
        _ => out.push((end, k)),
    };
    let line_end = |i: usize| text[i..].find('\n').map_or(b.len(), |n| i + n);
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    // Where a text in quotes ends, and whether that is its real end.
    let quoted = |mut e: usize, c: u8| {
        while e < b.len() && b[e] != c && (b[e] != b'\n' || l.long_text || c == b'`') {
            e += if b[e] == b'\\' && c != b'\'' { 2 } else { 1 };
        }
        let open = e >= b.len() && (l.long_text || c == b'`');
        // Never inside a character of several bytes.
        let mut e = (e + 1).min(b.len());
        while !text.is_char_boundary(e) {
            e += 1;
        }
        if e > 0 && b[e - 1] == b'\n' {
            e -= 1;
        }
        (e, if open { State::Text(c) } else { State::Normal })
    };
    let comment = |from: usize, close: &str| text[from..].find(close).map_or((b.len(), State::Comment), |n| (from + n + close.len(), State::Normal));
    let mut i = 0;
    let mut end = State::Normal;
    match (state, l.block) {
        (State::Comment, Some((_, close))) => {
            (i, end) = comment(0, close);
            push(i, Kind::Comment);
        }
        (State::Text(c), _) => {
            (i, end) = quoted(0, c);
            push(i, Kind::Text);
        }
        _ => {}
    }
    // Only blanks so far, and the first word of the line is still to come.
    let mut start = true;
    let mut can_be_key = true;
    while i < b.len() {
        let c = b[i];
        let before = i.checked_sub(1).map_or(b'\n', |p| b[p]);
        if c == b'\n' {
            (start, can_be_key) = (true, true);
            i += 1;
            push(i, Kind::Plain);
            continue;
        }
        if let Some((open, close)) = l.block
            && b[i..].starts_with(open.as_bytes())
        {
            (i, end) = comment(i + open.len(), close);
            push(i, Kind::Comment);
            continue;
        }
        // A "#" inside a word or an address isn't a comment.
        let apart = before.is_ascii_whitespace() || b"{}();,".contains(&before);
        if l.line.iter().any(|s| b[i..].starts_with(s.as_bytes()) && (s.len() > 1 && !b"-:rR".contains(&s.as_bytes()[0]) && before != b':' || start || apart && !(*s == ";"))) {
            i = line_end(i);
            push(i, Kind::Comment);
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            push(i, Kind::Plain);
            continue;
        }
        if l.sections && start && c == b'[' {
            i = line_end(i);
            push(i, Kind::Mark);
            continue;
        }
        let first = std::mem::replace(&mut start, false);
        // A quote inside a word is an apostrophe.
        if l.quotes.as_bytes().contains(&c) && !(c == b'\'' && word(before)) {
            let (e, open) = quoted(i + 1, c);
            end = open;
            let key = l.keys && can_be_key && text[e..].trim_start_matches(' ').starts_with(':');
            i = e.max(i + 1);
            push(i, if key { Kind::Key } else { Kind::Text });
            continue;
        }
        if l.variables && c == b'$' {
            let mut e = i + 1;
            if b.get(e) == Some(&b'{') {
                e = text[e..line_end(e)].find('}').map_or(e + 1, |n| e + n + 1);
            } else {
                while e < b.len() && word(b[e]) {
                    e += 1;
                }
            }
            i = e;
            push(i, Kind::Mark);
            continue;
        }
        if l.tags && c == b'<' {
            i += 1;
            while i < b.len() && (word(b[i]) || b"/!?:-".contains(&b[i])) {
                i += 1;
            }
            push(i, Kind::Mark);
            continue;
        }
        if word(c) {
            let mut e = i;
            while e < b.len() && (word(b[e]) || l.keys && b"-.".contains(&b[e])) {
                e += 1;
            }
            let w = &text[i..e];
            let after = text[e..line_end(e)].trim_start_matches([' ', '\t']);
            let key = l.keys && can_be_key && (first || !l.sections) && (after.starts_with('=') && !after.starts_with("==") || after.starts_with(':') && !after.starts_with("://"));
            let kind = if key {
                can_be_key = !l.sections;
                Kind::Key
            } else if l.words.contains(&w) || l.words.len() == SQL.len() && l.words.contains(&w.to_lowercase().as_str()) {
                Kind::Word
            } else if c.is_ascii_digit() && w.bytes().all(|c| c.is_ascii_hexdigit() || b".xX_".contains(&c)) {
                Kind::Number
            } else {
                Kind::Plain
            };
            i = e;
            push(i, kind);
            continue;
        }
        i += 1;
        push(i, Kind::Plain);
    }
    (out, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts<'a>(name: &str, text: &'a str) -> Vec<(&'a str, Kind)> {
        let mut from = 0;
        highlight(text, &language(name, text)).into_iter().map(|(to, k)| (&text[std::mem::replace(&mut from, to)..to], k)).filter(|p| p.1 != Kind::Plain).collect()
    }

    #[test]
    fn finds_the_pieces() {
        use Kind::*;
        assert_eq!(parts("my.cnf", "[mysqld]\nport = 3306 # default\nurl=http://a/#b\n"), [("[mysqld]", Mark), ("port", Key), ("3306", Number), ("# default", Comment), ("url", Key)]);
        assert_eq!(parts("a.yml", "image: \"a:b\"\nport: 80\nok: true"), [("image", Key), ("\"a:b\"", Text), ("port", Key), ("80", Number), ("ok", Key), ("true", Word)]);
        assert_eq!(parts("a.json", "{\"a\": \"b\", \"c\": null}"), [("\"a\"", Key), ("\"b\"", Text), ("\"c\"", Key), ("null", Word)]);
        assert_eq!(parts("run", "#!/bin/bash\nif [ $# ]; then echo \"$x\"; fi"), [("#!/bin/bash", Comment), ("if", Word), ("$", Mark), ("then", Word), ("echo", Word), ("\"$x\"", Text), ("fi", Word)]);
        assert_eq!(parts("a.c", "int x; /* a\nb */ // c"), [("int", Word), ("/* a\nb */", Comment), ("// c", Comment)]);
    }

    #[test]
    fn line_by_line_is_the_same() {
        for (name, text) in [("a.c", "int x; /* a\nint b\n*/ int c; // d\nint e"), ("a.sh", "echo \"a\nif b\\\n\" if 'c\n' then"), ("a.js", "let a = `b\nif` + \"c\nif"), ("a.conf", "a = \"b\nc = d")] {
            let l = language(name, text);
            let whole = highlight(text, &l);
            let kind = |at: usize, p: &[(usize, Kind)]| p.iter().find(|p| p.0 > at).map(|p| p.1);
            let (mut state, mut from) = (State::Normal, 0);
            for line in text.split('\n') {
                let (p, next) = pieces(line, &l, state);
                for i in 0..line.len() {
                    assert_eq!(kind(i, &p), kind(from + i, &whole), "{name} {line:?} {i}");
                }
                (state, from) = (next, from + line.len() + 1);
            }
        }
    }

    #[test]
    fn covers_any_text_without_breaking_characters() {
        for name in ["a.conf", "a.sh", "a.py", "a.html", "a.json", "a.rs", "a.sql", "a.ps1"] {
            for text in ["", "'", "\"\\", "\"\\ж", "ключ = \"знач", "`ж\n'ж", "${", "$", "<", "/*", "[ж", "don't\nit's", "\\\"ж\"\\"] {
                let h = highlight(text, &language(name, text));
                assert_eq!(h.last().map_or(0, |l| l.0), text.len(), "{name} {text:?}");
                assert!(h.iter().all(|p| text.is_char_boundary(p.0)));
            }
        }
    }
}
