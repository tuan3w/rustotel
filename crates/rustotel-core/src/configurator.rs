// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! Tracer configurators: `_TracerConfig` and the default / disabled / rule-based configurators of
//! `sdk/trace/__init__.py`, `RuleBasedConfigurator` of `sdk/util/_configurator.py` and the glob
//! predicate `_scope_name_matches_glob` of `sdk/util/instrumentation.py` (`fnmatch.fnmatch`).
//!
//! `RuleBasedConfigurator` is not generic over the config type as in Python: tracers are the
//! only users.

use crate::scope::InstrumentationScope;

/// `_TracerConfig`: per-tracer settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TracerConfig {
    /// Whether the tracer records spans; a disabled tracer hands out non-recording spans.
    pub is_enabled: bool,
}

impl Default for TracerConfig {
    /// `_TracerConfig.default()`: enabled.
    fn default() -> Self {
        TracerConfig { is_enabled: true }
    }
}

/// `_TracerConfiguratorT`: picks the [`TracerConfig`] of a scope. `Err` stands for an exception
/// raised by the configurator: the provider logs it and falls back to the default config.
pub type TracerConfigurator =
    Box<dyn Fn(&InstrumentationScope) -> Result<TracerConfig, String> + Send + Sync>;

/// `_InstrumentationScopePredicateT`.
pub type ScopePredicate = Box<dyn Fn(&InstrumentationScope) -> bool + Send + Sync>;

/// `RuleBasedConfigurator`: the first rule whose predicate matches wins.
pub struct RuleBasedConfigurator {
    rules: Vec<(ScopePredicate, TracerConfig)>,
    default_config: TracerConfig,
}

impl RuleBasedConfigurator {
    /// Rules are tried in order; `default_config` applies when none matches.
    pub fn new(rules: Vec<(ScopePredicate, TracerConfig)>, default_config: TracerConfig) -> Self {
        RuleBasedConfigurator {
            rules,
            default_config,
        }
    }

    /// The config of the first matching rule, else the default.
    pub fn configure(&self, scope: &InstrumentationScope) -> TracerConfig {
        self.rules
            .iter()
            .find(|(predicate, _)| predicate(scope))
            .map_or(self.default_config, |(_, config)| *config)
    }
}

/// `_default_tracer_configurator`: every tracer enabled.
pub fn default_tracer_configurator() -> TracerConfigurator {
    Box::new(|_| Ok(TracerConfig::default()))
}

/// `_disable_tracer_configurator`: every tracer disabled.
pub fn disable_tracer_configurator() -> TracerConfigurator {
    Box::new(|_| Ok(TracerConfig { is_enabled: false }))
}

/// Wraps a [`RuleBasedConfigurator`] as a [`TracerConfigurator`].
pub fn rule_based_tracer_configurator(configurator: RuleBasedConfigurator) -> TracerConfigurator {
    Box::new(move |scope| Ok(configurator.configure(scope)))
}

/// `_scope_name_matches_glob(glob_pattern)`: matches the scope name with `fnmatch` rules.
pub fn scope_name_matches_glob(glob_pattern: &str) -> ScopePredicate {
    let pattern: Vec<char> = glob_pattern.chars().collect();
    Box::new(move |scope| {
        let name: Vec<char> = scope.name.chars().collect();
        fnmatch(&pattern, &name)
    })
}

/// `fnmatch.fnmatchcase` on POSIX (`fnmatch.fnmatch` only adds `os.path.normcase`, the identity
/// there): `*`, `?`, `[seq]`, `[!seq]`; an unterminated `[` is literal.
fn fnmatch(pattern: &[char], name: &[char]) -> bool {
    match pattern.first() {
        None => name.is_empty(),
        Some('*') => {
            let rest = pattern
                .iter()
                .position(|&c| c != '*')
                .map_or(&pattern[pattern.len()..], |i| &pattern[i..]);
            rest.is_empty() || (0..=name.len()).any(|i| fnmatch(rest, &name[i..]))
        }
        Some('?') => !name.is_empty() && fnmatch(&pattern[1..], &name[1..]),
        Some('[') => match (parse_set(pattern), name.first()) {
            (Some(set), Some(&c)) => {
                set.matches(c) && fnmatch(&pattern[set.consumed..], &name[1..])
            }
            (Some(_), None) => false,
            (None, first) => first == Some(&'[') && fnmatch(&pattern[1..], &name[1..]),
        },
        Some(&p) => name.first() == Some(&p) && fnmatch(&pattern[1..], &name[1..]),
    }
}

/// A parsed `[...]` set of a glob pattern.
struct CharSet {
    members: Vec<char>,
    negated: bool,
    /// Pattern characters the set spans, brackets included.
    consumed: usize,
}

impl CharSet {
    fn matches(&self, c: char) -> bool {
        let mut i = 0;
        let mut found = false;
        while i < self.members.len() && !found {
            if i + 2 < self.members.len() && self.members[i + 1] == '-' {
                found = (self.members[i]..=self.members[i + 2]).contains(&c);
                i += 3;
            } else {
                found = self.members[i] == c;
                i += 1;
            }
        }
        found != self.negated
    }
}

/// Parses the `[...]` set `pattern` starts with; `None` when it has no closing bracket.
fn parse_set(pattern: &[char]) -> Option<CharSet> {
    let n = pattern.len();
    let mut end = 1;
    if end < n && pattern[end] == '!' {
        end += 1;
    }
    if end < n && pattern[end] == ']' {
        end += 1;
    }
    while end < n && pattern[end] != ']' {
        end += 1;
    }
    if end >= n {
        return None;
    }
    let inner = &pattern[1..end];
    let negated = inner.first() == Some(&'!');
    Some(CharSet {
        members: if negated { &inner[1..] } else { inner }.to_vec(),
        negated,
        consumed: end + 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glob(p: &str, n: &str) -> bool {
        let p: Vec<char> = p.chars().collect();
        let n: Vec<char> = n.chars().collect();
        fnmatch(&p, &n)
    }

    #[test]
    fn fnmatch_matches_python() {
        assert!(glob("module_name", "module_name"));
        assert!(!glob("module_name", "other_module_name"));
        assert!(glob(
            "opentelemetry.*",
            "opentelemetry.instrumentation.flask"
        ));
        assert!(glob("*", ""));
        assert!(glob("a?c", "abc"));
        assert!(!glob("a?c", "ac"));
        assert!(glob("[abc]x", "bx"));
        assert!(!glob("[!abc]x", "bx"));
        assert!(glob("[a-c]x", "bx"));
        assert!(glob("[", "["));
        assert!(glob("a[]b", "a[]b"));
        assert!(glob("*.py", "a/b.py"));
    }
}
