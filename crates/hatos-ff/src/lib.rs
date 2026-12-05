//! Shared fuzzy file path search for the `hff` CLI and the graphical Files app.
//!
//! HATOS: built on `hatos-ff-search`, a modified, C-free build of the FFF engine
//! (<https://github.com/dmtrKovalenko/fff>, MIT).
use hatos_ff_search::{
    FilePicker, FilePickerOptions, FuzzySearchOptions, PaginationArgs, QueryParser,
};
use std::{error::Error, io, path::Path};

/// Search a directory and return up to `limit` ranked paths relative to it.
///
/// # Errors
///
/// Returns an error if the directory is invalid, cannot be indexed, or is the filesystem root.
pub fn search(directory: &Path, query: &str, limit: usize) -> Result<Vec<String>, Box<dyn Error>> {
    let directory = directory.canonicalize()?;
    if !directory.is_dir() || directory.parent().is_none() {
        return Err(io::Error::other("choose a search directory below the filesystem root").into());
    }
    let base_path = directory
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("the search directory must be UTF-8"))?;
    let mut picker = FilePicker::new(FilePickerOptions {
        base_path,
        watch: false,
        ..FilePickerOptions::default()
    })?;
    picker.collect_files()?;
    let parser = QueryParser::default();
    let query = parser.parse(query);
    let options = FuzzySearchOptions {
        pagination: PaginationArgs { offset: 0, limit },
        ..FuzzySearchOptions::default()
    };
    Ok(picker
        .fuzzy_search(&query, None, options)
        .items
        .into_iter()
        .filter_map(|item| picker.file_relative_path(item))
        .collect())
}

#[cfg(test)]
mod tests {
    mod negative {
        use std::{ffi::OsStr, fs, io, os::unix::ffi::OsStrExt, path::Path};

        #[test]
        fn search_rejects_the_root_and_regular_files() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("file");
            fs::write(&file, "").unwrap();
            assert_eq!(
                super::super::search(Path::new("/"), "x", 16)
                    .unwrap_err()
                    .to_string(),
                "choose a search directory below the filesystem root"
            );
            assert_eq!(
                super::super::search(&file, "x", 16)
                    .unwrap_err()
                    .to_string(),
                "choose a search directory below the filesystem root"
            );
        }

        #[test]
        fn search_reports_a_missing_directory() {
            let dir = tempfile::tempdir().unwrap();
            let error = super::super::search(&dir.path().join("missing"), "x", 16).unwrap_err();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::NotFound
            );
        }

        #[test]
        fn search_rejects_a_non_utf8_directory() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(OsStr::from_bytes(b"bad\xff"));
            fs::create_dir(&path).unwrap();
            assert_eq!(
                super::super::search(&path, "x", 16)
                    .unwrap_err()
                    .to_string(),
                "the search directory must be UTF-8"
            );
        }
    }
}
