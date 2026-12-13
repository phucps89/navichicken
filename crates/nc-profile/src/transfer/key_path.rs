//! SSH key file paths stored in connection configs, resolved the way the
//! tunnel resolves them (`nc-tunnel`'s `expand_key_path`).

use std::path::{Component, Path, PathBuf};

/// Expands a leading `~/` (or `~\` on Windows) to the home directory. `None`
/// for a relative path or when there is no home directory: the tunnel refuses
/// those, so there is no file to read either.
pub(super) fn expand_key_path(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    if let Some(Component::Normal(first)) = components.next()
        && first == "~"
    {
        return std::env::home_dir().map(|home| home.join(components.as_path()));
    }
    path.is_absolute().then(|| path.to_path_buf())
}

/// A UNC (`\\server\share\…`, `//server/share/…`) or Windows verbatim/device
/// path (`\\?\…`, `\\.\…`). Merely checking such a path for existence makes
/// Windows connect to the named server (and offer the user's credentials), so
/// paths read from an imported file are never probed when they look like this.
pub(super) fn is_unc_or_verbatim(path: &Path) -> bool {
    let s = path.as_os_str().to_string_lossy();
    let mut chars = s.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('\\' | '/'), Some('\\' | '/'))
    )
}
