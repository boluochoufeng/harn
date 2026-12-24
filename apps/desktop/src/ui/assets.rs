//! Combines GPUI Kit icons with the workbench’s selected Lucide assets.

use std::borrow::Cow;

use gpui_kit::assets::{Assets as ComponentAssets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    HarnExtraIcons,
    [
        Activity,
        ArrowDown,
        ArrowLeft,
        ArrowRightLeft,
        ArrowUpRight,
        Bot,
        Brain,
        Circle,
        CircleAlert,
        CircleCheck,
        CircleDot,
        CircleSlash,
        CircleX,
        Clock,
        CodeXml,
        CornerDownRight,
        CornerLeftUp,
        Cpu,
        FileCode,
        FileDiff,
        FilePenLine,
        FileText,
        FolderGit2,
        FolderOpen,
        GitBranch,
        Globe,
        House,
        Image,
        LoaderCircle,
        MessageSquareQuote,
        Minimize2,
        PenLine,
        RefreshCw,
        Search,
        Send,
        Server,
        ShieldAlert,
        ShieldCheck,
        ShieldX,
        SlidersHorizontal,
        SquarePen,
        Terminal,
        TriangleAlert,
        WifiOff,
        Wrench,
        X,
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
            IconName::Eye,
            IconName::EyeOff,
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
            LucideIcon::Activity,
            LucideIcon::ArrowDown,
            LucideIcon::ArrowLeft,
            LucideIcon::ArrowRightLeft,
            LucideIcon::ArrowUpRight,
            LucideIcon::Bot,
            LucideIcon::Brain,
            LucideIcon::Circle,
            LucideIcon::CircleAlert,
            LucideIcon::CircleCheck,
            LucideIcon::CircleDot,
            LucideIcon::CircleSlash,
            LucideIcon::CircleX,
            LucideIcon::Clock,
            LucideIcon::CodeXml,
            LucideIcon::CornerDownRight,
            LucideIcon::CornerLeftUp,
            LucideIcon::Cpu,
            LucideIcon::FileCode,
            LucideIcon::FileDiff,
            LucideIcon::FilePenLine,
            LucideIcon::FileText,
            LucideIcon::FolderGit2,
            LucideIcon::FolderOpen,
            LucideIcon::GitBranch,
            LucideIcon::Globe,
            LucideIcon::House,
            LucideIcon::Image,
            LucideIcon::LoaderCircle,
            LucideIcon::MessageSquareQuote,
            LucideIcon::Minimize2,
            LucideIcon::PenLine,
            LucideIcon::RefreshCw,
            LucideIcon::Search,
            LucideIcon::Send,
            LucideIcon::Server,
            LucideIcon::ShieldAlert,
            LucideIcon::ShieldCheck,
            LucideIcon::ShieldX,
            LucideIcon::SlidersHorizontal,
            LucideIcon::SquarePen,
            LucideIcon::Terminal,
            LucideIcon::TriangleAlert,
            LucideIcon::WifiOff,
            LucideIcon::Wrench,
            LucideIcon::X,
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
