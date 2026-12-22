//! Application asset source combining GPUI Kit component icons with extra Lucide icons used
//! across the Harn workbench.

use std::borrow::Cow;

use gpui_kit::assets::{Assets as ComponentAssets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    HarnExtraIcons,
    [
        ArrowLeft,
        ArrowUpRight,
        Brain,
        CircleAlert,
        CircleCheck,
        CornerDownRight,
        FileDiff,
        FilePenLine,
        FileText,
        GitBranch,
        RefreshCw,
        Server,
        SquarePen,
        Terminal,
        Wrench,
        Zap,
    ]
);

/// Asset loader serving Harn's selected Lucide icons alongside GPUI Kit defaults.
pub(crate) struct HarnAssets;

impl AssetSource for HarnAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = HarnExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = ComponentAssets.list(path)?;
        paths.extend(HarnExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AssetSource as _;
    use gpui_kit::assets::IconName as LucideIcon;
    use gpui_kit::component::{IconName, IconNamed as _};

    use super::HarnAssets;

    #[test]
    fn every_used_icon_resolves_to_non_empty_svg() {
        let component_icons = [
            IconName::ArrowUp,
            IconName::Check,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::ChevronUp,
            IconName::Copy,
            IconName::Ellipsis,
            IconName::ExternalLink,
            IconName::Folder,
            IconName::Moon,
            IconName::PanelLeftClose,
            IconName::PanelLeftOpen,
            IconName::PanelRightClose,
            IconName::Plus,
            IconName::Search,
            IconName::Settings,
            IconName::Sun,
        ];
        for icon in component_icons {
            let path = icon.path();
            let bytes = HarnAssets
                .load(path.as_ref())
                .expect("asset load should succeed")
                .unwrap_or_else(|| panic!("missing component icon asset: {path}"));
            assert!(!bytes.is_empty(), "empty svg for {path}");
        }

        let extra_icons = [
            LucideIcon::ArrowLeft,
            LucideIcon::ArrowUpRight,
            LucideIcon::Brain,
            LucideIcon::CircleAlert,
            LucideIcon::CircleCheck,
            LucideIcon::CornerDownRight,
            LucideIcon::FileDiff,
            LucideIcon::FilePenLine,
            LucideIcon::FileText,
            LucideIcon::GitBranch,
            LucideIcon::RefreshCw,
            LucideIcon::Server,
            LucideIcon::SquarePen,
            LucideIcon::Terminal,
            LucideIcon::Wrench,
            LucideIcon::Zap,
        ];
        for icon in extra_icons {
            let path = icon.path();
            let bytes = HarnAssets
                .load(path.as_ref())
                .expect("asset load should succeed")
                .unwrap_or_else(|| panic!("missing extra lucide icon asset: {path}"));
            assert!(!bytes.is_empty(), "empty svg for {path}");
        }
    }
}
