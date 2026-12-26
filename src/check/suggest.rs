//! Suggestions for names that are not found: a similar name in scope ("did
//! you mean"), or the standard library module that provides it.

use super::{Checker, ModId, Vis, INTRINSICS, PRELUDE_TYPES};

/// Levenshtein distance, counting a swap of two neighbours as one edit.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[a.len()][b.len()]
}

/// The candidate most like `name`, if one is close enough to be a typo.
pub fn similar<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = match name.chars().count() {
        0..=2 => 0,
        3..=5 => 1,
        n => n / 3,
    };
    let lower = name.to_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for c in candidates {
        if c == name || c.contains('#') || c.is_empty() {
            continue;
        }
        let d = if c.to_lowercase() == lower {
            0
        } else {
            edit_distance(name, c)
        };
        if d <= limit && best.is_none_or(|(bd, bc)| d < bd || (d == bd && c < bc)) {
            best = Some((d, c));
        }
    }
    best.map(|(_, c)| c)
}

/// What kind of item a standard library module declares under a name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StdKind {
    Value,
    Type,
}

/// Public top-level items of the embedded standard library modules (not the
/// prelude, whose items are always visible): `(module, name, kind)`.
fn std_items() -> &'static [(&'static str, String, StdKind)] {
    use std::sync::OnceLock;
    static ITEMS: OnceLock<Vec<(&'static str, String, StdKind)>> = OnceLock::new();
    ITEMS.get_or_init(|| {
        let mut out = Vec::new();
        for (path, text) in crate::driver::STD_MODULES {
            if *path == "std.prelude" {
                continue;
            }
            for line in text.lines() {
                let Some(rest) = line.strip_prefix("pub ") else {
                    continue;
                };
                let mut kind = None;
                for w in rest.split_whitespace() {
                    match w {
                        "unsafe" | "async" | "copy" | "mut" => {}
                        "fn" | "const" | "static" => kind = Some(StdKind::Value),
                        "struct" | "enum" | "trait" | "type" => kind = Some(StdKind::Type),
                        _ => {
                            if let Some(k) = kind {
                                let n: String = w
                                    .chars()
                                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                                    .collect();
                                if !n.is_empty() {
                                    out.push((*path, n, k));
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }
        out
    })
}

impl Checker {
    /// Names visible at module level in `mid`: its own items and imports,
    /// the prelude and the intrinsics.
    pub fn visible_names(&self, mid: ModId) -> Vec<&str> {
        let mut out: Vec<&str> = self.modules[mid as usize]
            .scope
            .keys()
            .map(|s| s.as_str())
            .collect();
        if let Some(p) = self.prelude {
            out.extend(
                self.modules[p as usize]
                    .scope
                    .iter()
                    .filter(|(n, b)| {
                        b.vis == Vis::Pub
                            && !b.imported
                            && (!super::is_internal_name(n) || self.modules[mid as usize].is_std)
                    })
                    .map(|(n, _)| n.as_str()),
            );
        }
        out.extend(PRELUDE_TYPES.iter().map(|(_, n)| *n));
        out.extend(INTRINSICS.iter().map(|(n, _)| *n));
        out
    }

    /// Help for a name that is not in scope: a similar name, or the import
    /// that brings it in.
    pub fn unknown_name_help(
        &self,
        name: &str,
        want: StdKind,
        extra: &[&str],
        mid: ModId,
    ) -> Option<String> {
        let mut cands: Vec<&str> = extra.to_vec();
        cands.extend(self.visible_names(mid));
        // `North` for `Dir.North`
        let visible: Vec<&str> = cands.clone();
        for a in &self.adts {
            if a.is_enum() && a.variant_index(name).is_some() && visible.contains(&a.name.as_str())
            {
                return Some(format!(
                    "`{name}` is a variant of `{}`: write `{}.{name}`",
                    a.name, a.name
                ));
            }
        }
        if let Some(s) = similar(name, cands.iter().copied()) {
            return Some(format!("a similar name exists: `{s}`"));
        }
        // `math.sqrt` without `import std.math`
        if want == StdKind::Value
            && crate::driver::STD_MODULES
                .iter()
                .any(|(p, _)| p.strip_prefix("std.") == Some(name) && name != "prelude")
        {
            return Some(format!("add `import std.{name}` at the top of the file"));
        }
        let from: Vec<&str> = std_items()
            .iter()
            .filter(|(_, n, k)| n == name && (*k == want || want == StdKind::Value))
            .map(|(p, _, _)| *p)
            .collect();
        match from.as_slice() {
            [] => None,
            [p] => Some(format!("`{name}` is in `{p}`: add `import {p}.{{{name}}}`")),
            ps => Some(format!(
                "`{name}` is in {}: import it from one of them",
                ps.iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances() {
        assert_eq!(edit_distance("coutn", "count"), 1);
        assert_eq!(edit_distance("lenght", "length"), 1);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(similar("compte", ["compute", "main"]), Some("compute"));
        assert_eq!(similar("x", ["y"]), None);
        assert_eq!(similar("X", ["x"]), Some("x"));
        assert_eq!(similar("abc", ["xyz"]), None);
    }
}
