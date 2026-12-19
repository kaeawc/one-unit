//! `cfg` predicates, as `#[cfg(...)]`, `cfg!(...)` and `[target.'cfg(...)'.dependencies]` write them, and their value
//! on a target. No I/O.
//!
//! A predicate a target doesn't fix (a feature, `test`, `debug_assertions`, a cfg a build script sets) is unknown, and
//! it is the same choice on every target: a feature is on or off for both. So a predicate differs between two targets
//! when some choice of its unknowns gives it one value on one and the other on the other.

/// A target, by the cfg values it fixes: `target_*` keys and the names `unix` and `windows` (what
/// [`crate::platforms`] looks for).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target<'a> {
    /// The target's triple, which `[target.<triple>.dependencies]` names.
    pub triple: &'a str,
    /// `key = "value"` predicates. A key named here is fixed: the values listed hold, and every other one doesn't.
    pub values: &'a [(&'a str, &'a str)],
    /// Name predicates, such as `unix`, and whether they hold.
    pub names: &'a [(&'a str, bool)],
}

/// The keys both targets below fix. `target_feature` and `target_has_atomic` aren't: their lists are long, and a
/// predicate on them counts as unknown.
const COMMON: [(&str, &str); 3] = [("target_family", "unix"), ("target_pointer_width", "64"), ("target_endian", "little")];
const UNIX: [(&str, bool); 2] = [("unix", true), ("windows", false)];

/// macOS on Apple silicon.
pub const AARCH64_MACOS: Target<'static> = Target {
    triple: "aarch64-apple-darwin",
    values: &[
        ("target_os", "macos"),
        ("target_vendor", "apple"),
        ("target_arch", "aarch64"),
        ("target_env", ""),
        COMMON[0],
        COMMON[1],
        COMMON[2],
    ],
    names: &UNIX,
};

/// Linux on x86-64, with glibc.
pub const X86_64_LINUX: Target<'static> = Target {
    triple: "x86_64-unknown-linux-gnu",
    values: &[
        ("target_os", "linux"),
        ("target_vendor", "unknown"),
        ("target_arch", "x86_64"),
        ("target_env", "gnu"),
        COMMON[0],
        COMMON[1],
        COMMON[2],
    ],
    names: &UNIX,
};

/// A cfg predicate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cfg {
    All(Vec<Cfg>),
    Any(Vec<Cfg>),
    Not(Box<Cfg>),
    /// `key = "value"`.
    Value(String, String),
    /// `name`.
    Name(String),
    /// A form no target fixes, such as `version("1.80")` or `not()` with other than one argument: unknown.
    Other(String),
}

/// The predicate in `text`, the inside of `cfg(...)`; `None` when it isn't one.
pub fn parse(text: &str) -> Option<Cfg> {
    let tokens = tokens(text)?;
    let mut at = 0;
    let cfg = predicate(&tokens, &mut at)?;
    (at == tokens.len()).then_some(cfg)
}

#[derive(Debug, PartialEq, Eq)]
enum Token<'a> {
    Ident(&'a str),
    Str(&'a str),
    Open,
    Close,
    Comma,
    Equals,
}

fn tokens(text: &str) -> Option<Vec<Token<'_>>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b if b.is_ascii_whitespace() => i += 1,
            b'(' | b')' | b',' | b'=' => {
                out.push(match b {
                    b'(' => Token::Open,
                    b')' => Token::Close,
                    b',' => Token::Comma,
                    _ => Token::Equals,
                });
                i += 1;
            }
            b'"' => {
                let start = i + 1;
                i = start;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                out.push(Token::Str(text.get(start..i)?));
                i += 1;
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                out.push(Token::Ident(&text[start..i]));
            }
            _ => return None,
        }
    }
    Some(out)
}

fn predicate(tokens: &[Token<'_>], at: &mut usize) -> Option<Cfg> {
    let Token::Ident(name) = tokens.get(*at)? else { return None };
    *at += 1;
    match tokens.get(*at) {
        Some(Token::Equals) => {
            let Token::Str(value) = tokens.get(*at + 1)? else { return None };
            *at += 2;
            Some(Cfg::Value((*name).to_owned(), (*value).to_owned()))
        }
        Some(Token::Open) => {
            *at += 1;
            let mut args = Vec::new();
            let mut other = false;
            while tokens.get(*at)? != &Token::Close {
                match predicate(tokens, at) {
                    Some(arg) => args.push(arg),
                    // `version("1.80")`: a literal where a predicate goes.
                    None if matches!(tokens.get(*at), Some(Token::Str(_))) => {
                        other = true;
                        *at += 1;
                    }
                    None => return None,
                }
                match tokens.get(*at)? {
                    Token::Comma => *at += 1,
                    Token::Close => {}
                    _ => return None,
                }
            }
            *at += 1;
            Some(match *name {
                "all" if !other => Cfg::All(args),
                "any" if !other => Cfg::Any(args),
                "not" if !other && args.len() == 1 => Cfg::Not(Box::new(args.remove(0))),
                _ => Cfg::Other(format!("{name}(...)")),
            })
        }
        _ => Some(Cfg::Name((*name).to_owned())),
    }
}

impl Target<'_> {
    /// What the target says of a leaf: `None` when it doesn't fix it.
    fn fixes(&self, leaf: &Cfg) -> Option<bool> {
        match leaf {
            Cfg::Value(key, value) => {
                let mut fixed = self.values.iter().filter(|(k, _)| k == key).peekable();
                fixed.peek()?;
                Some(fixed.any(|(_, v)| v == value))
            }
            Cfg::Name(name) => self.names.iter().find(|(n, _)| n == name).map(|&(_, holds)| holds),
            _ => None,
        }
    }
}

impl Cfg {
    /// Its value on `target` with the unknowns open: `None` when they decide it.
    pub fn on(&self, target: &Target<'_>) -> Option<bool> {
        match self {
            Cfg::All(args) | Cfg::Any(args) => {
                let decides = matches!(self, Cfg::Any(_));
                let mut open = false;
                for arg in args {
                    match arg.on(target) {
                        Some(value) if value == decides => return Some(decides),
                        Some(_) => {}
                        None => open = true,
                    }
                }
                if open { None } else { Some(!decides) }
            }
            Cfg::Not(arg) => arg.on(target).map(|value| !value),
            leaf => target.fixes(leaf),
        }
    }

    /// Whether code under it is surely left out on `target`.
    pub fn off(&self, target: &Target<'_>) -> bool {
        self.on(target) == Some(false)
    }

    /// Whether some choice of the unknowns makes it hold on `on` and not on `against`: code under it is on `on` alone.
    pub fn only_on(&self, on: &Target<'_>, against: &Target<'_>) -> bool {
        self.some_choice(on, against, |a, b| a && !b)
    }

    /// Whether some choice of the unknowns gives it a value on `a` other than on `b`.
    pub fn differs(&self, a: &Target<'_>, b: &Target<'_>) -> bool {
        self.some_choice(a, b, |x, y| x != y)
    }

    /// Whether `test(value on a, value on b)` holds for some choice of the unknowns, the same choice on both. Past 12
    /// unknowns, too many to try, it says yes.
    fn some_choice(&self, a: &Target<'_>, b: &Target<'_>, test: impl Fn(bool, bool) -> bool) -> bool {
        let mut unknown = Vec::new();
        self.unknowns(a, b, &mut unknown);
        if unknown.len() > 12 {
            return true;
        }
        (0u32..1 << unknown.len()).any(|bits| {
            let choice = |leaf: &Cfg| unknown.iter().position(|u| *u == leaf).is_some_and(|i| bits >> i & 1 == 1);
            test(self.value(a, &choice), self.value(b, &choice))
        })
    }

    fn unknowns<'c>(&'c self, a: &Target<'_>, b: &Target<'_>, out: &mut Vec<&'c Cfg>) {
        match self {
            Cfg::All(args) | Cfg::Any(args) => args.iter().for_each(|arg| arg.unknowns(a, b, out)),
            Cfg::Not(arg) => arg.unknowns(a, b, out),
            leaf => {
                if (a.fixes(leaf).is_none() || b.fixes(leaf).is_none()) && !out.contains(&leaf) {
                    out.push(leaf);
                }
            }
        }
    }

    fn value(&self, target: &Target<'_>, choice: &dyn Fn(&Cfg) -> bool) -> bool {
        match self {
            Cfg::All(args) => args.iter().all(|arg| arg.value(target, choice)),
            Cfg::Any(args) => args.iter().any(|arg| arg.value(target, choice)),
            Cfg::Not(arg) => !arg.value(target, choice),
            leaf => target.fixes(leaf).unwrap_or_else(|| choice(leaf)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(text: &str) -> Cfg {
        parse(text).unwrap_or_else(|| panic!("cfg({text})"))
    }

    const MAC: Target<'static> = AARCH64_MACOS;
    const LINUX: Target<'static> = X86_64_LINUX;

    #[test]
    fn parses_the_forms_people_write() {
        assert_eq!(cfg("unix"), Cfg::Name("unix".into()));
        assert_eq!(cfg(r#"target_os = "macos""#), Cfg::Value("target_os".into(), "macos".into()));
        assert_eq!(
            cfg(r#"all(unix, not(target_os = "macos"),)"#),
            Cfg::All(vec![Cfg::Name("unix".into()), Cfg::Not(Box::new(Cfg::Value("target_os".into(), "macos".into())))])
        );
        assert_eq!(cfg(r#"version("1.80")"#), Cfg::Other("version(...)".into()));
        assert_eq!(cfg("not(a, b)"), Cfg::Other("not(...)".into()));
        for bad in ["", "all(", "a b", "a = b", "a = \"b\" c", "#x"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_target_fixes_its_own_keys_and_names() {
        assert_eq!(cfg(r#"target_os = "macos""#).on(&MAC), Some(true));
        assert_eq!(cfg(r#"target_os = "macos""#).on(&LINUX), Some(false));
        assert_eq!(cfg("windows").on(&MAC), Some(false));
        assert_eq!(cfg(r#"feature = "x""#).on(&MAC), None);
        assert_eq!(cfg(r#"all(feature = "x", windows)"#).on(&MAC), Some(false), "one false decides all");
        assert_eq!(cfg(r#"any(feature = "x", unix)"#).on(&MAC), Some(true), "one true decides any");
        assert!(cfg(r#"target_os = "linux""#).off(&MAC));
        assert!(!cfg("test").off(&MAC));
    }

    #[test]
    fn differs_when_some_choice_of_the_unknowns_tells_the_targets_apart() {
        assert!(cfg(r#"target_os = "macos""#).differs(&MAC, &LINUX));
        assert!(cfg(r#"target_arch = "aarch64""#).differs(&MAC, &LINUX));
        assert!(!cfg("unix").differs(&MAC, &LINUX));
        assert!(!cfg(r#"feature = "x""#).differs(&MAC, &LINUX), "a feature is the same choice on both");
        assert!(!cfg("hv").differs(&MAC, &LINUX), "a build script's cfg is unknown");
        assert!(cfg(r#"all(test, target_vendor = "apple")"#).differs(&MAC, &LINUX));
        assert!(!cfg(r#"all(windows, target_vendor = "apple")"#).differs(&MAC, &LINUX));
    }

    #[test]
    fn only_on_is_code_one_target_has_and_the_other_doesnt() {
        let linux_only = cfg(r#"target_os = "linux""#);
        assert!(linux_only.only_on(&LINUX, &MAC));
        assert!(!linux_only.only_on(&MAC, &LINUX));
        assert!(cfg(r#"not(target_os = "linux")"#).only_on(&MAC, &LINUX));
        assert!(cfg(r#"any(feature = "a", target_os = "macos")"#).only_on(&MAC, &LINUX), "with `a` off");
    }

    #[test]
    fn too_many_unknowns_to_try_differ() {
        let many: Vec<String> = (0..13).map(|i| format!("f{i}")).collect();
        assert!(cfg(&format!("all({})", many.join(", "))).differs(&MAC, &LINUX));
        assert!(!cfg(&format!("all({})", many[..12].join(", "))).differs(&MAC, &LINUX));
    }
}
