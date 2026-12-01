//! The Rewrite dialog's matcher chips (`lib/rewrite/matcher.ts` and
//! `MatcherChips.tsx`): which requests a rewrite of this flow applies to.
//! "Ignore query" (method, host, path) is the default; "Advanced…" opens
//! the full matcher builder.

use pm_model::{KvMatch, Matcher, Pattern, PatternKind, Scheme};

/// A chip's mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatchMode {
    Exact,
    Path,
    Glob,
}

impl MatchMode {
    pub const ALL: [MatchMode; 3] = [MatchMode::Exact, MatchMode::Path, MatchMode::Glob];

    pub fn id(self) -> &'static str {
        match self {
            MatchMode::Exact => "exact",
            MatchMode::Path => "path",
            MatchMode::Glob => "glob",
        }
    }

    pub fn from_id(id: &str) -> Option<MatchMode> {
        MatchMode::ALL.into_iter().find(|m| m.id() == id)
    }
}

/// What a flow offers to match on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowTarget {
    pub method: String,
    pub scheme: Scheme,
    pub host: String,
    pub port: u16,
    pub path: String,
    /// Decoded query pairs, in order.
    pub query: Vec<(String, String)>,
}

/// A path segment that looks like an id: numbers, UUIDs, long hex or tokens.
pub fn is_id_like(segment: &str) -> bool {
    let all = |f: fn(char) -> bool| !segment.is_empty() && segment.chars().all(f);
    let hex = |c: char| c.is_ascii_hexdigit();
    let uuid = segment.len() == 36
        && segment.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                hex(c)
            }
        });
    all(|c| c.is_ascii_digit())
        || uuid
        || (segment.len() >= 12 && all(hex))
        || (segment.len() >= 16
            && segment.chars().any(|c| c.is_ascii_digit())
            && all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
}

/// `/users/42/posts` → `/users/*/posts`: id-like segments become `*`.
pub fn suggest_glob(path: &str) -> String {
    path.split('/')
        .map(|s| if !s.is_empty() && is_id_like(s) { "*" } else { s })
        .collect::<Vec<_>>()
        .join("/")
}

fn default_port(scheme: Scheme) -> u16 {
    match scheme {
        Scheme::Https | Scheme::Wss => 443,
        Scheme::Http | Scheme::Ws => 80,
    }
}

fn pattern(kind: PatternKind, value: &str, case_insensitive: bool) -> Pattern {
    Pattern {
        kind,
        value: value.to_owned(),
        case_insensitive,
    }
}

pub fn matcher_for(target: &FlowTarget, mode: MatchMode, any_method: bool) -> Matcher {
    Matcher {
        methods: if any_method {
            vec![]
        } else {
            vec![target.method.clone()]
        },
        host: Some(pattern(PatternKind::Exact, &target.host, true)),
        port: (target.port != default_port(target.scheme)).then_some(target.port),
        path: Some(match mode {
            MatchMode::Glob => pattern(PatternKind::Glob, &suggest_glob(&target.path), false),
            _ => pattern(PatternKind::Exact, &target.path, false),
        }),
        query: match mode {
            MatchMode::Exact => target
                .query
                .iter()
                .map(|(name, value)| KvMatch {
                    name: name.clone(),
                    value: Some(pattern(PatternKind::Exact, value, false)),
                    negate: false,
                })
                .collect(),
            _ => vec![],
        },
        ..Matcher::default()
    }
}

/// Which chip a matcher is, if any (else it was edited by hand: Advanced).
pub fn mode_of(target: &FlowTarget, matcher: &Matcher) -> Option<(MatchMode, bool)> {
    [MatchMode::Path, MatchMode::Exact, MatchMode::Glob]
        .into_iter()
        .flat_map(|mode| [(mode, false), (mode, true)])
        .find(|(mode, any)| matcher_for(target, *mode, *any) == *matcher)
}

/// The chip picked: a mode, or `None` for Advanced (a matcher edited by hand).
#[derive(Clone, Debug, PartialEq)]
pub struct MatchChoice {
    pub mode: Option<MatchMode>,
    pub any_method: bool,
    pub matcher: Matcher,
}

impl MatchChoice {
    /// The chip for `matcher` on `target`, or Advanced.
    pub fn of(target: &FlowTarget, matcher: Matcher) -> MatchChoice {
        match mode_of(target, &matcher) {
            Some((mode, any_method)) => MatchChoice {
                mode: Some(mode),
                any_method,
                matcher,
            },
            None => MatchChoice {
                mode: None,
                any_method: false,
                matcher,
            },
        }
    }

    /// A chip, or Advanced (`None`), keeping "Any method".
    pub fn pick(&self, target: &FlowTarget, mode: Option<MatchMode>) -> MatchChoice {
        self.pick_with(target, mode, self.any_method)
    }

    /// Flips "Any method" (off under Advanced).
    pub fn toggle_any_method(&self, target: &FlowTarget) -> MatchChoice {
        if self.mode.is_none() {
            return self.clone();
        }
        self.pick_with(target, self.mode, !self.any_method)
    }

    fn pick_with(&self, target: &FlowTarget, mode: Option<MatchMode>, any_method: bool) -> MatchChoice {
        MatchChoice {
            mode,
            any_method,
            matcher: match mode {
                Some(mode) => matcher_for(target, mode, any_method),
                None => self.matcher.clone(),
            },
        }
    }
}

/// A chip: its id (`exact`, `path`, `glob`, `advanced`), label and tooltip.
pub struct Chip {
    pub id: &'static str,
    pub mode: Option<MatchMode>,
    pub label: &'static str,
    pub title: &'static str,
}

pub const CHIPS: [Chip; 4] = [
    Chip {
        id: "exact",
        mode: Some(MatchMode::Exact),
        label: "Exact URL",
        title: "This path with these query parameters",
    },
    Chip {
        id: "path",
        mode: Some(MatchMode::Path),
        label: "Ignore query",
        title: "This path, any query string",
    },
    Chip {
        id: "glob",
        mode: Some(MatchMode::Glob),
        label: "Path glob",
        title: "Id-like path segments become *",
    },
    Chip {
        id: "advanced",
        mode: None,
        label: "Advanced…",
        title: "Edit the matcher",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> FlowTarget {
        FlowTarget {
            method: "GET".into(),
            scheme: Scheme::Https,
            host: "api.example.com".into(),
            port: 443,
            path: "/v1/users/42/orders/3f2c9a1e-5b7d-4c11-9a2b-0d1e2f3a4b5c".into(),
            query: vec![("page".into(), "2".into())],
        }
    }

    #[test]
    fn suggests_a_star_for_id_like_segments() {
        assert_eq!(suggest_glob(&target().path), "/v1/users/*/orders/*");
        assert!(!is_id_like("v1"));
        assert!(is_id_like("deadbeefcafe"));
        assert!(!is_id_like("checkout"));
        assert!(is_id_like("tok_9aZ81kLmQpRs7Xy"));
        assert!(!is_id_like("long-words-without-digits"));
    }

    #[test]
    fn builds_each_mode_and_recognises_it_again() {
        let t = target();
        let path = matcher_for(&t, MatchMode::Path, false);
        assert_eq!(path.methods, ["GET"]);
        assert_eq!(path.port, None);
        assert!(path.query.is_empty());
        assert_eq!(path.path.as_ref().unwrap().kind, PatternKind::Exact);
        assert_eq!(
            matcher_for(&t, MatchMode::Exact, true).query,
            [KvMatch {
                name: "page".into(),
                value: Some(Pattern::exact("2")),
                negate: false
            }]
        );
        let other_port = FlowTarget {
            port: 8443,
            ..t.clone()
        };
        assert_eq!(matcher_for(&other_port, MatchMode::Glob, false).port, Some(8443));
        for mode in MatchMode::ALL {
            assert_eq!(mode_of(&t, &matcher_for(&t, mode, true)), Some((mode, true)));
        }
        let mut by_hand = matcher_for(&t, MatchMode::Path, false);
        by_hand.client_app = Some(Pattern::exact("Safari"));
        assert_eq!(mode_of(&t, &by_hand), None);
    }

    #[test]
    fn a_choice_follows_its_chips() {
        let t = target();
        let c = MatchChoice::of(&t, matcher_for(&t, MatchMode::Path, false));
        assert_eq!((c.mode, c.any_method), (Some(MatchMode::Path), false));
        let any = c.toggle_any_method(&t);
        assert!(any.matcher.methods.is_empty());
        let glob = any.pick(&t, Some(MatchMode::Glob));
        assert_eq!(glob.matcher, matcher_for(&t, MatchMode::Glob, true));
        let advanced = glob.pick(&t, None);
        assert_eq!(advanced.mode, None);
        assert_eq!(
            advanced.matcher, glob.matcher,
            "Advanced starts from the chip's matcher"
        );
        assert_eq!(
            advanced.toggle_any_method(&t),
            advanced,
            "Any method is off under Advanced"
        );
    }
}
