use crate::panel::{Listing, ListingError};
use crate::vfs::{ListOptions, Location};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

pub fn read_provider_results(origin: &Location, items: &[PathBuf], opts: ListOptions) -> Listing {
    let remote = matches!(origin, Location::Remote { .. });
    let mut groups = BTreeMap::<String, HashMap<String, &PathBuf>>::new();
    for path in items {
        let Some(path_text) = path.to_str() else { continue; };
        let split = if remote {
            crate::remote::split(path_text)
        } else {
            Some(path_text.rsplit_once('/').map_or((String::new(), path_text.to_owned()), |(parent, name)| (parent.into(), name.into())))
        };
        if let Some((parent, name)) = split {
            groups.entry(parent).or_default().insert(name, path);
        }
    }

    let mut out = Vec::new();
    let zip = match origin {
        Location::Archive { archive, .. } => {
            let index = Arc::new(crate::archive::ArchiveIndex::open(archive)
                .map_err(|error| ListingError::filesystem(archive, error))?);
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
                let entries = session.call(|provider| provider.list(&parent)).map_err(|error| format!("{parent}: {error}"))?;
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
        _ => return Err("Search results do not have a supported provider.".to_owned().into()),
    };
    Ok((out, zip))
}
