//! The git options that keep a repository's own config from naming a program Octet's git runs.
//!
//! A file anything in a work tree can write (an agent, say) holds the repository's own config:
//! `.git/config`, the worktree's config, and the files they include. A filter driver defined
//! there is not the user's. [`repo_filter_overrides`] reads what `git config --list
//! --show-scope -z` printed and gives the `-c` options that switch off, for one git call, every
//! filter driver that config defines. Each caller runs git its own way and refuses in its own
//! words; the parsing and the rule for names are here, once.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;

/// Why a listing gives no overrides: the caller refuses its git call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterRefusal {
    /// The listing is not what `git config --list --show-scope -z` writes whole: it does not end
    /// with a NUL, or it ends inside an entry.
    NotWhole,
    /// The repository's own config defines a driver whose name `-c` cannot carry exactly: it
    /// holds `=`, a NUL or a line break. The name's bytes, as git listed them.
    Unnameable(Vec<u8>),
}

/// The keys set at repository level, from what `git config --list --show-scope -z` printed: in
/// the `local` and `worktree` scopes, which take in the files they include. Keys are as git
/// lists them (section and variable lowercased, a subsection as written). `None` when the
/// listing is not whole.
pub fn repository_keys(listing: &[u8]) -> Option<Vec<&[u8]>> {
    let Some(entries) = listing.strip_suffix(b"\0") else {
        return listing.is_empty().then(Vec::new);
    };
    // `scope NUL key LF value NUL`, or `scope NUL key NUL` for a key with no value.
    let fields: Vec<&[u8]> = entries.split(|&b| b == 0).collect();
    let (pairs, []) = fields.as_chunks::<2>() else {
        return None;
    };
    let keys = pairs
        .iter()
        .filter(|[scope, _]| matches!(*scope, b"local" | b"worktree"))
        .filter_map(|[_, entry]| entry.split(|&b| b == b'\n').next())
        .collect();
    Some(keys)
}

/// The name of the filter driver whose program `key` sets (`filter.<name>.clean`, `.smudge` or
/// `.process`), if it sets one. The name runs to the key's last dot, so it may hold dots.
pub fn filter_program(key: &[u8]) -> Option<&[u8]> {
    let rest = key.strip_prefix(b"filter.")?;
    let dot = rest.iter().rposition(|&b| b == b'.')?;
    matches!(&rest[dot + 1..], b"clean" | b"smudge" | b"process").then_some(&rest[..dot])
}

/// Whether `-c filter.<name>.<setting>=` names the driver `name` exactly. Git splits `-c` at its
/// first `=`, and a NUL or a line break cannot stand in an argument or a config key, so a name
/// holding one cannot be named. Any other byte, UTF-8 or not, is passed as it is.
fn nameable(name: &[u8]) -> bool {
    !name.iter().any(|b| matches!(b, b'=' | 0 | b'\n' | b'\r'))
}

/// The name of the filter driver that `key` marks required (`filter.<name>.required`), if it
/// does.
fn filter_required(key: &[u8]) -> Option<&[u8]> {
    key.strip_prefix(b"filter.")?.strip_suffix(b".required")
}

/// The `-c` options that switch off, for one git call, every filter driver the repository's own
/// config defines, from what `git config --list --show-scope -z` printed: for each driver whose
/// `clean`, `smudge` or `process` the `local` or `worktree` scope sets (or a file either
/// includes), `filter.<name>.clean=`, `.smudge=`, `.process=` and `.required=false`, each after
/// a `-c`. Git reads `-c` after every config file and runs no command that is empty, so the
/// driver does nothing and the files pass as they are. A driver the repository only marks
/// `required` gets `.required=false` alone: the repository cannot make git fail for a driver
/// with no program, and the user's own program for it still runs. Each driver comes once, in
/// the order listed, named by the exact bytes git listed (so an argument may not be UTF-8).
/// Drivers of the user's global and system config are otherwise left alone.
///
/// What a caller gets: with a driver switched off, git reads and stores the files unfiltered (a
/// git-crypt repository's plaintext, a `git lfs install --local` repository's whole large files
/// in the object store, under whatever ref the caller writes). And `required=false` for a driver
/// the repository only marks required also turns off the user's own global `required` for it: if
/// the user's program for that driver fails, the git call goes on with the unfiltered content
/// instead of failing.
///
/// # Errors
///
/// [`FilterRefusal::NotWhole`] when the listing is not whole, and
/// [`FilterRefusal::Unnameable`] for the first driver whose name `-c` cannot carry.
pub fn repo_filter_overrides(listing: &[u8]) -> Result<Vec<OsString>, FilterRefusal> {
    let keys = repository_keys(listing).ok_or(FilterRefusal::NotWhole)?;
    // Each driver once, and whether the repository sets a program of it.
    let mut drivers: Vec<(&[u8], bool)> = Vec::new();
    for key in keys {
        let (name, program) = match (filter_program(key), filter_required(key)) {
            (Some(name), _) => (name, true),
            (None, Some(name)) => (name, false),
            (None, None) => continue,
        };
        if !nameable(name) {
            return Err(FilterRefusal::Unnameable(name.to_vec()));
        }
        match drivers.iter_mut().find(|(listed, _)| *listed == name) {
            Some((_, listed)) => *listed |= program,
            None => drivers.push((name, program)),
        }
    }
    let overrides = drivers.iter().flat_map(|&(name, program)| {
        let settings: &[&str] = if program {
            &["clean=", "smudge=", "process=", "required=false"]
        } else {
            &["required=false"]
        };
        settings.iter().flat_map(move |setting| {
            let option = [&b"filter."[..], name, b".", setting.as_bytes()].concat();
            [OsString::from("-c"), OsString::from_vec(option)]
        })
    });
    Ok(overrides.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    /// `entries` as `git config --list --show-scope -z` writes them: `scope NUL key LF value
    /// NUL`, the value being whatever follows the first line break of an entry.
    fn listing(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (scope, entry) in entries {
            out.extend_from_slice(scope.as_bytes());
            out.push(0);
            out.extend_from_slice(entry);
            out.push(0);
        }
        out
    }

    fn shown(overrides: &[OsString]) -> Vec<Vec<u8>> {
        overrides
            .iter()
            .map(|arg| arg.as_encoded_bytes().to_vec())
            .collect()
    }

    /// The options that switch off the driver `name`.
    fn off(name: &[u8]) -> Vec<Vec<u8>> {
        ["clean=", "smudge=", "process=", "required=false"]
            .iter()
            .flat_map(|setting| {
                let option = [&b"filter."[..], name, b".", setting.as_bytes()].concat();
                [b"-c".to_vec(), option]
            })
            .collect()
    }

    #[test]
    fn the_users_own_drivers_and_other_settings_are_left_alone() {
        let mine = listing(&[
            ("system", b"filter.lfs.clean\ngit-lfs clean -- %f"),
            ("global", b"filter.mine.process\nmine"),
            ("command", b"filter.cmd.clean\ncat"),
            ("global", b"filter.lfs.required\ntrue"),
            ("local", b"core.bare\nfalse"),
            ("local", b"filterx.y.clean\ncat"),
            ("local", b"filter.clean\ncat"),
            ("local", b"filter.x.cleaner\ncat"),
        ]);
        assert_eq!(repo_filter_overrides(&mine), Ok(vec![]));
        assert_eq!(repo_filter_overrides(b""), Ok(vec![]));
    }

    /// A repository-level `required` alone gets `required=false` alone: a
    /// repository cannot make git fail for a driver with no program, and
    /// the user's own program for that driver still runs.
    #[test]
    fn a_repository_required_alone_is_only_made_not_required() {
        let required = |name: &[u8]| {
            vec![
                b"-c".to_vec(),
                [&b"filter."[..], name, b".required=false"].concat(),
            ]
        };
        let alone = listing(&[
            ("global", b"filter.g.clean\nmine"),
            ("local", b"filter.g.required\ntrue"),
        ]);
        let got = repo_filter_overrides(&alone).expect("overrides");
        assert_eq!(shown(&got), required(b"g"));
        let worktree = listing(&[("worktree", b"filter.w.x.required\ntrue")]);
        let got = repo_filter_overrides(&worktree).expect("overrides");
        assert_eq!(shown(&got), required(b"w.x"));
        // With a program of the repository's too, before or after it: the
        // four overrides, once.
        for entries in [
            [
                ("local", &b"filter.g.required\ntrue"[..]),
                ("local", b"filter.g.clean\nevil"),
            ],
            [
                ("local", &b"filter.g.smudge\nevil"[..]),
                ("local", b"filter.g.required\ntrue"),
            ],
        ] {
            let got = repo_filter_overrides(&listing(&entries)).expect("overrides");
            assert_eq!(shown(&got), off(b"g"), "{entries:?}");
        }
        // A `required` alone whose name `-c` cannot carry is refused too.
        let bad = listing(&[("local", b"filter.a=b.required\ntrue")]);
        assert_eq!(
            repo_filter_overrides(&bad),
            Err(FilterRefusal::Unnameable(b"a=b".to_vec()))
        );
    }

    /// Git keeps a subsection's case, so two drivers whose names differ only in case are two
    /// drivers: one the repository only marks required gets `required=false` alone, the other
    /// with a program its four overrides, whichever comes first.
    #[test]
    fn drivers_whose_names_differ_only_in_case_are_two_drivers() {
        let required = vec![b"-c".to_vec(), b"filter.G.required=false".to_vec()];
        let both = listing(&[
            ("local", b"filter.G.required\ntrue"),
            ("local", b"filter.g.clean\nevil"),
        ]);
        let got = repo_filter_overrides(&both).expect("overrides");
        assert_eq!(shown(&got), [required.clone(), off(b"g")].concat());
        let reversed = listing(&[
            ("worktree", b"filter.g.clean\nevil"),
            ("local", b"filter.G.required\ntrue"),
        ]);
        let got = repo_filter_overrides(&reversed).expect("overrides");
        assert_eq!(shown(&got), [off(b"g"), required].concat());
    }

    #[test]
    fn each_repository_driver_is_switched_off_once_by_its_exact_bytes() {
        let repo = listing(&[
            ("local", b"filter.x.clean\nevil"),
            ("local", b"filter.x.smudge\nevil"),
            ("worktree", b"filter.Up.Per.process\nevil"),
            ("local", b"filter.lone.smudge\nevil"),
            // Not UTF-8: passed as the bytes git listed, which `-c` names exactly.
            ("local", b"filter.\xff.clean\nevil"),
            ("worktree", b"filter.x\xffy.clean\nevil"),
            // A key with no value (`[filter "bare"] clean`) still names the driver.
            ("local", b"filter.bare.clean"),
        ]);
        let want: Vec<Vec<u8>> = [&b"x"[..], b"Up.Per", b"lone", b"\xff", b"x\xffy", b"bare"]
            .iter()
            .flat_map(|name| off(name))
            .collect();
        let got = repo_filter_overrides(&repo).expect("overrides");
        assert_eq!(shown(&got), want);
    }

    #[test]
    fn a_driver_name_minus_c_cannot_carry_is_refused_by_its_bytes() {
        for name in [&b"x=y"[..], b"=", b"a\rb", b"\r"] {
            let key = [&b"filter."[..], name, b".clean\nevil"].concat();
            for scope in ["local", "worktree"] {
                let bad = listing(&[("local", b"filter.ok.clean\ncat"), (scope, &key)]);
                assert_eq!(
                    repo_filter_overrides(&bad),
                    Err(FilterRefusal::Unnameable(name.to_vec())),
                    "{scope} {name:?}"
                );
            }
        }
        // A NUL or a line feed cannot reach a name through a whole listing (they end a field
        // and a key), but the rule refuses them all the same.
        for name in [&b"a\0b"[..], b"a\nb", b"a\rb", b"a=b", b"\0", b"\n"] {
            assert!(!nameable(name), "{name:?}");
        }
        for name in [&b"x"[..], b"Up.Per", b"\xff", b"a b", b"", b"a\tb"] {
            assert!(nameable(name), "{name:?}");
        }
    }

    #[test]
    fn a_listing_git_did_not_write_whole_is_refused() {
        for bad in [
            b"local\0filter.x.clean\nevil".to_vec(),
            b"local\0filter.x.clean\nevil\0local\0".to_vec(),
            b"local\0filter.x.clean".to_vec(),
            b"local\0".to_vec(),
        ] {
            assert_eq!(
                repo_filter_overrides(&bad),
                Err(FilterRefusal::NotWhole),
                "{bad:?}"
            );
            assert_eq!(repository_keys(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn repository_keys_are_the_local_and_worktree_ones() {
        let all = listing(&[
            ("system", b"core.editor\nvi"),
            ("global", b"user.name\nMe"),
            ("local", b"core.hookspath\nhooks"),
            ("worktree", b"gpg.program\ngpg2"),
            ("command", b"core.pager\ncat"),
            ("local", b"core.bare"),
        ]);
        let keys = repository_keys(&all).expect("keys");
        assert_eq!(
            keys,
            vec![&b"core.hookspath"[..], b"gpg.program", b"core.bare"]
        );
        assert_eq!(repository_keys(b""), Some(vec![]));
        assert_eq!(filter_program(b"filter.a.b.process"), Some(&b"a.b"[..]));
        assert_eq!(filter_program(b"filter.a.required"), None);
        assert_eq!(filter_program(b"core.hookspath"), None);
    }
}
