//! Workspace roots recorded from the `initialize` request.

use std::path::PathBuf;

use lsp_types::Uri;

use crate::paths::uri_to_path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub uri: Uri,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Workspace {
    /// The deprecated `rootUri`, kept for clients that send only that.
    pub root_uri: Option<Uri>,
    /// `workspaceFolders` as sent by the client.
    pub folders: Vec<Folder>,
}

impl Workspace {
    pub fn new(root_uri: Option<Uri>, folders: Vec<Folder>) -> Self {
        Workspace { root_uri, folders }
    }

    /// Local directories to analyse: the workspace folders, or `rootUri`
    /// when the client sent no folders. Non-`file:` URIs are skipped.
    pub fn roots(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        let uris: Vec<&Uri> = if self.folders.is_empty() {
            self.root_uri.iter().collect()
        } else {
            self.folders.iter().map(|f| &f.uri).collect()
        };
        for uri in uris {
            if let Some(p) = uri_to_path(uri) {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn u(s: &str) -> Uri {
        Uri::from_str(s).unwrap()
    }
    fn folder(s: &str) -> Folder {
        Folder {
            uri: u(s),
            name: "n".into(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn folders_win_over_root_uri() {
        let w = Workspace::new(
            Some(u("file:///root")),
            vec![folder("file:///a%20b"), folder("file:///c")],
        );
        assert_eq!(w.roots(), vec![PathBuf::from("/a b"), PathBuf::from("/c")]);
    }

    #[cfg(unix)]
    #[test]
    fn root_uri_fallback_and_filtering() {
        let w = Workspace::new(Some(u("file:///root")), vec![]);
        assert_eq!(w.roots(), vec![PathBuf::from("/root")]);
        let w = Workspace::new(
            None,
            vec![
                folder("vscode-vfs://x/y"),
                folder("file:///d"),
                folder("file:///d"),
            ],
        );
        assert_eq!(w.roots(), vec![PathBuf::from("/d")]);
        assert!(Workspace::default().roots().is_empty());
    }
}
