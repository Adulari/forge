//! One linear-time wildcard matcher shared by `.forge/ci.toml` selectors and workflow path filters.
//!
//! A recursive matcher is exponential on `a*a*a*…b` against a long run of `a`, and both pattern
//! sources are user-controlled files, so this walks the pattern once and keeps the set of text
//! offsets still reachable: O(pattern x text) time, O(text) space, no recursion.

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Style {
    /// `*` (and `**`) match any run of characters; `?` is literal.
    Flat,
    /// GitHub path globs: `*` and `?` stay inside a path segment, `**` crosses them and eats a
    /// following `/`.
    Path,
}

pub(super) fn matches(pattern: &str, text: &str, style: Style) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let mut reach = vec![false; t.len() + 1];
    reach[0] = true;
    let mut next = vec![false; t.len() + 1];
    let mut i = 0;
    while i < p.len() {
        next.fill(false);
        match p[i] {
            b'*' if style == Style::Flat || p.get(i + 1) == Some(&b'*') => {
                let mut run = 1;
                while p.get(i + run) == Some(&b'*') {
                    run += 1;
                }
                i += if style == Style::Flat { run } else { 2 };
                if style == Style::Path && p.get(i) == Some(&b'/') {
                    i += 1;
                }
                let mut carry = false;
                for (n, r) in next.iter_mut().zip(&reach) {
                    carry |= *r;
                    *n = carry;
                }
            }
            b'*' => {
                i += 1;
                let mut carry = false;
                for k in 0..=t.len() {
                    carry |= reach[k];
                    next[k] = carry;
                    if k < t.len() && t[k] == b'/' {
                        carry = false;
                    }
                }
            }
            b'?' if style == Style::Path => {
                i += 1;
                for k in 0..t.len() {
                    next[k + 1] = reach[k] && t[k] != b'/';
                }
            }
            c => {
                i += 1;
                for k in 0..t.len() {
                    next[k + 1] = reach[k] && t[k] == c;
                }
            }
        }
        std::mem::swap(&mut reach, &mut next);
    }
    reach[t.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn old_path(p: &[u8], t: &[u8]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some(b'*') if p.get(1) == Some(&b'*') => {
                let rest = p[2..].strip_prefix(b"/").unwrap_or(&p[2..]);
                (0..=t.len()).any(|i| old_path(rest, &t[i..]))
            }
            Some(b'*') => (0..=t.len())
                .take_while(|&i| i == 0 || t[i - 1] != b'/')
                .any(|i| old_path(&p[1..], &t[i..])),
            Some(b'?') => !t.is_empty() && t[0] != b'/' && old_path(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && old_path(&p[1..], &t[1..]),
        }
    }

    fn old_flat(p: &[u8], t: &[u8]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some(b'*') => (0..=t.len()).any(|i| old_flat(&p[1..], &t[i..])),
            Some(c) => t.first() == Some(c) && old_flat(&p[1..], &t[1..]),
        }
    }

    #[test]
    fn pathological_patterns_return_quickly() {
        let text = "a".repeat(5000);
        let pattern = "a*a*a*a*a*a*a*a*a*a*b";
        let start = Instant::now();
        assert!(!matches(pattern, &text, Style::Flat));
        assert!(!matches(pattern, &text, Style::Path));
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn agrees_with_the_recursive_definition_on_every_small_input() {
        let alphabet = [b'a', b'b', b'/', b'*', b'?'];
        let words = |max: usize| {
            let mut out = vec![Vec::new()];
            let mut frontier = vec![Vec::new()];
            for _ in 0..max {
                let mut grown = Vec::new();
                for w in &frontier {
                    for c in alphabet {
                        let mut n: Vec<u8> = w.clone();
                        n.push(c);
                        grown.push(n);
                    }
                }
                out.extend(grown.iter().cloned());
                frontier = grown;
            }
            out
        };
        let patterns = words(5);
        let texts: Vec<Vec<u8>> = words(5)
            .into_iter()
            .filter(|w| !w.contains(&b'*') && !w.contains(&b'?'))
            .collect();
        for p in &patterns {
            let ps = std::str::from_utf8(p).unwrap();
            for t in &texts {
                let ts = std::str::from_utf8(t).unwrap();
                assert_eq!(
                    matches(ps, ts, Style::Path),
                    old_path(p, t),
                    "{ps:?} {ts:?}"
                );
                if !p.contains(&b'?') {
                    assert_eq!(
                        matches(ps, ts, Style::Flat),
                        old_flat(p, t),
                        "{ps:?} {ts:?}"
                    );
                }
            }
        }
    }
}
