use std::{
    io::{ErrorKind, Result},
    path::Path,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Provider {
    Jj,
    Git,
}

// Stop at the innermost checkout. Never fall through to Git on a jj load error.
pub(crate) fn checkout(dir: &Path) -> Result<Option<(Provider, &Path)>> {
    for root in dir.ancestors() {
        for (name, provider) in [(".jj", Provider::Jj), (".git", Provider::Git)] {
            match root.join(name).symlink_metadata() {
                Ok(_) => return Ok(Some((provider, root))),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(None)
}
