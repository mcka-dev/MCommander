use crate::panel::{Listing, ListingError};
use crate::vfs::{ListOptions, Location};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

pub fn read_provider_results(
    origin: &Location,
    items: &[PathBuf],
    opts: ListOptions,
    packers: &crate::plugins::packer::Packers,
) -> Listing {
    let remote = matches!(origin, Location::Remote { .. });
    let mut groups = BTreeMap::<String, HashMap<String, &PathBuf>>::new();
    for path in items {
        let Some(path_text) = path.to_str() else {
            continue;
        };
        let split = if remote {
            crate::remote::split(path_text)
        } else {
            Some(
                path_text
                    .rsplit_once('/')
                    .map_or((String::new(), path_text.to_owned()), |(parent, name)| {
                        (parent.into(), name.into())
                    }),
            )
        };
        if let Some((parent, name)) = split {
            groups.entry(parent).or_default().insert(name, path);
        }
    }

    let mut out = Vec::new();
    let zip = match origin {
        Location::Archive { archive, .. } => {
            let index = Arc::new(
                packers
                    .open(archive, None)
                    .map_err(|error| ListingError::filesystem(archive, error))?,
            );
            for (parent, group) in groups {
                for mut entry in index.children(&parent) {
                    if let Some(path) = group.get(&entry.name).filter(|_| !entry.is_parent) {
                        entry.full_path = Some((*path).clone());
                        entry.display = Some(path.to_string_lossy().into_owned());
                        out.push(entry);
                    }
                }
            }
            Some(index)
        }
        Location::Remote { conn, .. } => {
            let mut session = crate::remote::JobSession::open(conn).map_err(|error| error.to_string())?;
            for (parent, group) in groups {
                let entries = session
                    .call(|provider| provider.list(&parent))
                    .map_err(|error| format!("{parent}: {error}"))?;
                for mut entry in crate::remote::to_file_entries(entries, opts.show_hidden) {
                    if let Some(path) = group.get(&entry.name).filter(|_| !entry.is_parent) {
                        entry.full_path = Some((*path).clone());
                        entry.display = Some(path.to_string_lossy().into_owned());
                        out.push(entry);
                    }
                }
            }
            None
        }
        _ => {
            return Err("Search results do not have a supported provider."
                .to_owned()
                .into());
        }
    };
    Ok((out, zip))
}

pub(crate) fn read_wfx_results(items: &[PathBuf], mut read: impl FnMut(String) -> Listing) -> Listing {
    let mut groups = BTreeMap::<&str, HashMap<&str, &PathBuf>>::new();
    for path in items {
        let path_text = path.to_str().ok_or("Invalid WFX path".to_owned())?;
        let (dir, name) = path_text
            .rsplit_once('\\')
            .ok_or("Invalid WFX result".to_owned())?;
        groups.entry(dir).or_default().insert(name, path);
    }
    let mut out = Vec::new();
    for (dir, group) in groups {
        for mut entry in read(format!("{dir}\\"))?.0 {
            if let Some(path) = group.get(entry.name.as_str()).filter(|_| !entry.is_parent) {
                entry.full_path = Some((*path).clone());
                entry.display = Some(path.to_string_lossy().into_owned());
                out.push(entry);
            }
        }
    }
    Ok((out, None))
}
