//! The icons pelican draws: gpui-component's default set plus the few
//! extra Lucide icons named here, embedded one by one rather than the whole
//! catalog.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

gpui_kit_assets::icon_assets!(
    Extra,
    [
        Activity,
        ChartLine,
        ChartSpline,
        Circle,
        CircleQuestionMark,
        Copy,
        Keyboard,
        Plug,
        Repeat,
        Send,
        SendHorizontal,
        Server,
        Trash,
        Usb,
        Workflow,
        X,
        Zap,
    ]
);

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match Extra.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = Extra.list(path)?;
        all.extend(gpui_kit_assets::Assets.list(path)?);
        all.sort();
        all.dedup();
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit_assets::IconName;

    /// Every icon pelican uses must load, or it draws as nothing.
    #[test]
    fn every_icon_used_is_embedded() {
        for name in [
            IconName::Activity,
            IconName::ChartLine,
            IconName::CircleQuestionMark,
            IconName::Usb,
            IconName::Zap,
            IconName::Search,
            IconName::ChevronDown,
            IconName::FileText,
            IconName::Copy,
            IconName::Trash,
            IconName::Workflow,
        ] {
            let path = name.path();
            assert!(Assets.load(&path).unwrap().is_some(), "{path} missing");
        }
    }
}
