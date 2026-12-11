// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! A prefix index over Starlette routes.
//!
//! Stock Starlette finds the matching route by running every route's `path_regex` against the
//! path. Every such regex is `^<escaped literal text><groups...>$`, so the literal text before
//! the first parameter is a necessary condition for a match. [`RouteIndex`] checks that
//! condition for all routes at once and returns the few routes whose regex still has to run.

use std::collections::HashMap;

/// The literal text of `path_format` before its first `{`, e.g. `/items/` for
/// `/items/{item_id}`; a fully literal format is returned whole. `None` when `path_format` does
/// not start with `/` (a `Host` route, whose format is a host name).
pub fn literal_prefix(path_format: &str) -> Option<&str> {
    path_format.starts_with('/').then(|| {
        path_format
            .split_once('{')
            .map_or(path_format, |(prefix, _)| prefix)
    })
}

/// What is known about the paths a route can match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefix<'a> {
    /// The route has no parameter: its regex is `^<escaped path>$`, so only this path matches.
    /// Python's `$` also matches before a trailing `\n`, so that path plus `\n` is a candidate
    /// as well.
    Exact(&'a str),
    /// Every matching path starts with this text.
    Starts(&'a str),
    /// Nothing is known (`Host` routes, unknown route classes): always a candidate.
    Any,
}

impl<'a> Prefix<'a> {
    /// The prefix a route with this Starlette `path_format` implies: [`Prefix::Any`] without a
    /// path format or without a leading `/`, [`Prefix::Exact`] for a format without `{`,
    /// otherwise [`Prefix::Starts`] with [`literal_prefix`]. A stray `{` that Starlette treats
    /// as literal only makes the prefix shorter, which stays a necessary condition.
    pub fn from_path_format(path_format: Option<&'a str>) -> Self {
        match path_format.and_then(literal_prefix) {
            None => Self::Any,
            Some(prefix) if path_format == Some(prefix) => Self::Exact(prefix),
            Some(prefix) => Self::Starts(prefix),
        }
    }
}

/// Maps a request path to the routes that could match it.
///
/// Construction is `O(total prefix bytes)`. A lookup hashes the path prefix at each distinct
/// prefix length that fits the path (so it costs `O(distinct lengths x average prefix length)`,
/// independent of the number of routes), plus one hash of the whole path for the exact routes,
/// plus sorting the candidates, which are few.
#[derive(Debug, Clone, Default)]
pub struct RouteIndex {
    exact: HashMap<Box<str>, Vec<usize>>,
    starts: HashMap<Box<str>, Vec<usize>>,
    start_lengths: Vec<usize>,
    any: Vec<usize>,
}

impl RouteIndex {
    /// Indexes the routes; entry `i` describes route `i`.
    pub fn new(prefixes: &[Prefix<'_>]) -> Self {
        let mut index = Self::default();
        for (route, prefix) in prefixes.iter().enumerate() {
            match prefix {
                Prefix::Exact(path) => index.exact.entry(Box::from(*path)).or_default().push(route),
                Prefix::Starts(text) => index
                    .starts
                    .entry(Box::from(*text))
                    .or_default()
                    .push(route),
                Prefix::Any => index.any.push(route),
            }
        }
        index.start_lengths = index.starts.keys().map(|prefix| prefix.len()).collect();
        index.start_lengths.sort_unstable();
        index.start_lengths.dedup();
        index
    }

    /// Clears `out` and fills it with the ascending indexes of the routes that could match
    /// `path`: a superset of the routes whose compiled `path_regex` matches, in route order so
    /// that the first real match is the one Starlette would pick. Allocates only if `out` must
    /// grow.
    pub fn candidates(&self, path: &str, out: &mut Vec<usize>) {
        out.clear();
        if let Some(routes) = self.exact.get(path) {
            out.extend_from_slice(routes);
        }
        if let Some(routes) = path
            .strip_suffix('\n')
            .and_then(|path| self.exact.get(path))
        {
            out.extend_from_slice(routes);
        }
        for &length in &self.start_lengths {
            if length > path.len() {
                break;
            }
            if let Some(routes) = path
                .get(..length)
                .and_then(|prefix| self.starts.get(prefix))
            {
                out.extend_from_slice(routes);
            }
        }
        out.extend_from_slice(&self.any);
        out.sort_unstable();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(index: &RouteIndex, path: &str) -> Vec<usize> {
        let mut out = vec![99];
        index.candidates(path, &mut out);
        out
    }

    #[test]
    fn literal_prefix_stops_at_the_first_parameter() {
        assert_eq!(literal_prefix("/items/{item_id}"), Some("/items/"));
        assert_eq!(literal_prefix("/items"), Some("/items"));
        assert_eq!(literal_prefix("/{a}/{b}"), Some("/"));
        assert_eq!(literal_prefix("/"), Some("/"));
        assert_eq!(literal_prefix("/a{b"), Some("/a"));
        assert_eq!(literal_prefix("example.org"), None);
        assert_eq!(literal_prefix(""), None);
        assert_eq!(literal_prefix("{a}"), None);
    }

    #[test]
    fn prefix_from_path_format() {
        assert_eq!(Prefix::from_path_format(None), Prefix::Any);
        assert_eq!(Prefix::from_path_format(Some("host.example")), Prefix::Any);
        assert_eq!(
            Prefix::from_path_format(Some("/a/b")),
            Prefix::Exact("/a/b")
        );
        assert_eq!(
            Prefix::from_path_format(Some("/a/{b}")),
            Prefix::Starts("/a/")
        );
        assert_eq!(
            Prefix::from_path_format(Some("/{path}")),
            Prefix::Starts("/")
        );
    }

    #[test]
    fn exact_routes_match_the_path_and_its_trailing_newline_variant() {
        let index = RouteIndex::new(&[
            Prefix::Exact("/a"),
            Prefix::Exact("/b"),
            Prefix::Exact("/a"),
        ]);
        assert_eq!(candidates(&index, "/a"), [0, 2]);
        assert_eq!(candidates(&index, "/a\n"), [0, 2]);
        assert_eq!(candidates(&index, "/b"), [1]);
        assert_eq!(candidates(&index, "/a/"), Vec::<usize>::new());
        assert_eq!(candidates(&index, ""), Vec::<usize>::new());
        assert_eq!(candidates(&index, "\n"), Vec::<usize>::new());
    }

    #[test]
    fn starts_routes_match_every_fitting_prefix_length() {
        let index = RouteIndex::new(&[
            Prefix::Starts("/api/v1/"),
            Prefix::Starts("/"),
            Prefix::Starts("/api/"),
            Prefix::Starts("/api/v1/"),
        ]);
        assert_eq!(candidates(&index, "/api/v1/x"), [0, 1, 2, 3]);
        assert_eq!(candidates(&index, "/api/x"), [1, 2]);
        assert_eq!(candidates(&index, "/other"), [1]);
        assert_eq!(candidates(&index, "/api/v1"), [1, 2]);
        assert_eq!(candidates(&index, "x"), Vec::<usize>::new());
    }

    #[test]
    fn any_routes_are_always_candidates_in_order() {
        let index = RouteIndex::new(&[
            Prefix::Any,
            Prefix::Exact("/a"),
            Prefix::Any,
            Prefix::Starts("/a"),
        ]);
        assert_eq!(candidates(&index, "/a"), [0, 1, 2, 3]);
        assert_eq!(candidates(&index, "/z"), [0, 2]);
    }

    #[test]
    fn non_char_boundary_prefix_lengths_are_skipped() {
        let index = RouteIndex::new(&[Prefix::Starts("/ab"), Prefix::Starts("/é")]);
        assert_eq!(candidates(&index, "/é"), [1]);
        assert_eq!(candidates(&index, "/éx"), [1]);
        assert_eq!(candidates(&index, "/ab"), [0]);
        assert_eq!(candidates(&index, "/e"), Vec::<usize>::new());
    }

    #[test]
    fn empty_index_has_no_candidates() {
        assert_eq!(candidates(&RouteIndex::new(&[]), "/a"), Vec::<usize>::new());
    }

    #[test]
    fn out_keeps_its_capacity() {
        let index = RouteIndex::new(&[Prefix::Starts("/")]);
        let mut out = Vec::with_capacity(8);
        index.candidates("/a", &mut out);
        index.candidates("/b", &mut out);
        assert_eq!(out, [0]);
        assert_eq!(out.capacity(), 8);
    }

    /// Reference matcher for routes built from `/literal/{param}/...` shapes: the regex Starlette
    /// compiles is `^lit(?P<p>[^/]+)lit...$`, evaluated here with Python's `$` rule.
    fn reference_matches(format: &str, path: &str) -> bool {
        fn go(format: &str, path: &str) -> bool {
            match format.split_once('{') {
                None => path == format || path.strip_suffix('\n') == Some(format),
                Some((literal, rest)) => {
                    let Some(path) = path.strip_prefix(literal) else {
                        return false;
                    };
                    let after_param = rest.split_once('}').map_or("", |(_, after)| after);
                    (1..=path.len())
                        .filter(|&end| path.is_char_boundary(end) && !path[..end].contains('/'))
                        .any(|end| go(after_param, &path[end..]))
                }
            }
        }
        go(format, path)
    }

    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            usize::try_from(self.0 % bound as u64).unwrap_or(0)
        }
    }

    #[test]
    fn candidates_are_an_ordered_superset_of_the_matching_routes() {
        let segments = ["a", "b", "ab", "", "é", "x y"];
        let mut rng = Xorshift(0x9E37_79B9_7F4A_7C15);
        let mut out = Vec::new();
        for _ in 0..400 {
            let formats: Vec<String> = (0..=rng.next(7))
                .map(|_| {
                    let mut format = String::new();
                    for _ in 0..=rng.next(2) {
                        format.push('/');
                        if rng.next(3) == 0 {
                            format.push_str("{p}");
                        } else {
                            format.push_str(segments[rng.next(segments.len())]);
                        }
                    }
                    format
                })
                .collect();
            let prefixes: Vec<Prefix<'_>> = formats
                .iter()
                .map(|format| Prefix::from_path_format(Some(format)))
                .collect();
            let index = RouteIndex::new(&prefixes);
            for _ in 0..40 {
                let mut path = String::new();
                for _ in 0..rng.next(4) {
                    path.push('/');
                    path.push_str(segments[rng.next(segments.len())]);
                }
                if rng.next(8) == 0 {
                    path.push('\n');
                }
                index.candidates(&path, &mut out);
                assert!(
                    out.windows(2).all(|pair| pair[0] < pair[1]),
                    "{out:?} not ascending"
                );
                for (route, format) in formats.iter().enumerate() {
                    if reference_matches(format, &path) {
                        assert!(
                            out.contains(&route),
                            "route {format:?} matches {path:?} but is not in {out:?}"
                        );
                    }
                }
            }
        }
    }
}
