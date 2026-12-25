use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

use crate::icons::Icon;

/// Embedded asset source serving Pylon's vector icons directly from compiled bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct PylonAssets;

impl AssetSource for PylonAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(Icon::from_path(path).map(|icon| Cow::Borrowed(icon.bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_end_matches('/');
        let items = Icon::all()
            .iter()
            .map(|icon| icon.path())
            .filter(|icon_path| {
                if prefix.is_empty() {
                    true
                } else {
                    icon_path.starts_with(prefix)
                        && icon_path.as_bytes().get(prefix.len()) == Some(&b'/')
                }
            })
            .map(SharedString::from)
            .collect();
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assets_load_every_icon_and_list_directories() {
        let assets = PylonAssets;
        for &ic in Icon::all() {
            let loaded = assets.load(ic.path()).unwrap();
            assert_eq!(loaded.as_deref(), Some(ic.bytes()));
        }
        assert!(assets.load("icons/does-not-exist.svg").unwrap().is_none());

        assert_eq!(assets.list("").unwrap().len(), 139);
        assert_eq!(assets.list("icons").unwrap().len(), 139);
        assert_eq!(assets.list("icons/outline").unwrap().len(), 121);
        assert_eq!(assets.list("icons/filled").unwrap().len(), 11);
    }
}
