use crate::vfs::Location;

pub(crate) fn supported(location: &Location) -> bool {
    location.logical_fs_path().is_some() || matches!(location, Location::Archive { .. } | Location::Remote { .. })
}

fn same_tree(left: &Location, right: &Location) -> bool {
    match (left, right) {
        (Location::Archive { archive: left, .. }, Location::Archive { archive: right, .. }) => left == right,
        (Location::Remote { conn: left, .. }, Location::Remote { conn: right, .. }) => left.id == right.id,
        _ => left.logical_fs_path().is_some() && right.logical_fs_path().is_some(),
    }
}

pub(crate) fn below(location: &Location, base: &Location) -> Option<Vec<String>> {
    if let (Some(location), Some(base)) = (location.logical_fs_path(), base.logical_fs_path()) {
        return Some(location.strip_prefix(base).ok()?.components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned()).collect());
    }
    if !same_tree(location, base) { return None; }
    let mut location = location.clone();
    let mut parts = Vec::new();
    while &location != base {
        let (parent, name) = location.parent()?;
        if !same_tree(&parent, base) { return None; }
        parts.push(name);
        location = parent;
    }
    parts.reverse();
    Some(parts)
}

pub(crate) enum Match {
    Unrelated,
    Missing,
    Candidate(Location),
}

pub(crate) fn matching(previous: &Location, current: &Location, peer: &Location, strict_parent: bool) -> Match {
    if !supported(peer) { return Match::Unrelated; }
    if let Some(parts) = below(current, previous).filter(|parts| !parts.is_empty()) {
        let mut candidate = peer.clone();
        for part in parts {
            if matches!(part.as_str(), "" | "." | "..") || part.contains(['/', '\\'])
                || candidate.logical_fs_path().is_some() && part.contains(':')
            {
                return Match::Missing;
            }
            candidate = candidate.child_dir(&part);
        }
        Match::Candidate(candidate)
    } else if let Some(parts) = below(previous, current).filter(|parts| !parts.is_empty()) {
        let mut candidate = peer.clone();
        for _ in parts {
            let Some((parent, _)) = candidate.parent().filter(|(parent, _)| same_tree(parent, peer)) else { return Match::Missing };
            candidate = parent;
        }
        if strict_parent && !current.caption().eq_ignore_ascii_case(&candidate.caption()) {
            return Match::Missing;
        }
        Match::Candidate(candidate)
    } else {
        Match::Unrelated
    }
}

#[test]
fn mirrored_relative_paths_stay_inside_archive_and_network_roots() {
    let archive = |inner: &str| Location::Archive { archive: r"C:\資料.zip".into(), inner: inner.into() };
    let share = Location::fs(r"\\server\share\app");
    let Match::Candidate(result) = matching(&archive("app"), &archive("app/module/資料"), &share, true) else { panic!("matching descent"); };
    assert_eq!(result, Location::fs(r"\\server\share\app\module\資料"));
    let Match::Candidate(result) = matching(&archive("app/module/資料"), &archive("app"), &result, true) else { panic!("matching ascent"); };
    assert_eq!(result, share);
    assert!(matches!(matching(&archive("app/module"), &archive(""), &share, false), Match::Missing));
    assert!(matches!(matching(&archive("app"), &archive("app/C:child"), &share, false), Match::Missing));
}
