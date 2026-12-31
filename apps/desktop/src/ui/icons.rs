use egui::{Color32, Rect, Response, Sense, Ui, Vec2, Widget, WidgetInfo, Role};

macro_rules! asset {
    ($name:literal) => {{
        (
            $name,
            include_bytes!(concat!("../../assets/icons/", $name, ".svg")) as &'static [u8],
        )
    }};
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Icon {
    Chart,
    ReadingStats,
    Torto,
    Table,
    AlertCircle,
    AtSign,
    BookOpen,
    StandardTheme,
    UserTheme,
    SingleColumn,
    DoubleColumn,
    ScrollPage,
    Check,
    BookText,
    Bot,
    BrainCircuit,
    CheckCircle,
    CircleArrowRight,
    CircleHelp,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Cloud,
    Copy,
    ExternalLink,
    Eye,
    File,
    Footnote,
    Folder,
    FolderOpen,
    FolderMove,
    Globe,
    Highlighter,
    SelectionCopy,
    SelectionHighlight,
    SelectionNote,
    SelectionRemoveHighlight,
    SelectionAi,

    Info,
    Keyboard,
    Languages,
    Library,
    GridView,
    ListFilter,
    ListView,
    ListTree,
    WandSparkles,
    Mail,
    Maximize2,
    Menu,
    MessageCircle,
    MessageCircleQuestion,
    MessageSquarePlus,
    MessageSquareText,
    Minimize2,
    Minus,
    Monitor,
    Moon,
    PanelLeft { open: bool },
    PanelRight { open: bool },
    Pencil,
    Pin,
    PinOff,
    Plus,
    RefreshCw,
    ScanText,
    Search,
    Send,
    Server,
    Settings,
    SquarePen,
    Sun,
    Target,
    TextSelect,
    Trash2,
    Type,
    FontSettings,
    X,
}

impl Icon {
    #[cfg(test)]
    const ALL: [Self; 80] = [
        Self::Chart,
        Self::ReadingStats,
        Self::Torto,
        Self::Table,
        Self::AlertCircle,
        Self::AtSign,
        Self::BookOpen,
        Self::StandardTheme,
        Self::UserTheme,
        Self::SingleColumn,
        Self::DoubleColumn,
        Self::ScrollPage,
        Self::Check,
        Self::BookText,
        Self::Bot,
        Self::BrainCircuit,
        Self::CheckCircle,
        Self::CircleArrowRight,
        Self::CircleHelp,
        Self::ChevronDown,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::Cloud,
        Self::Copy,
        Self::ExternalLink,
        Self::Eye,
        Self::File,
        Self::Footnote,
        Self::Folder,
        Self::FolderOpen,
        Self::FolderMove,
        Self::Globe,
        Self::Highlighter,
        Self::SelectionCopy,
        Self::SelectionHighlight,
        Self::SelectionNote,
        Self::SelectionRemoveHighlight,
        Self::SelectionAi,

        Self::Info,
        Self::Keyboard,
        Self::Languages,
        Self::Library,
        Self::GridView,
        Self::ListFilter,
        Self::ListView,
        Self::ListTree,
        Self::WandSparkles,
        Self::Mail,
        Self::Maximize2,
        Self::Menu,
        Self::MessageCircle,
        Self::MessageCircleQuestion,
        Self::MessageSquarePlus,
        Self::MessageSquareText,
        Self::Minimize2,
        Self::Minus,
        Self::Monitor,
        Self::Moon,
        Self::PanelLeft { open: true },
        Self::PanelLeft { open: false },
        Self::PanelRight { open: true },
        Self::PanelRight { open: false },
        Self::Pencil,
        Self::Pin,
        Self::PinOff,
        Self::Plus,
        Self::ScanText,
        Self::Search,
        Self::Send,
        Self::Server,
        Self::Settings,
        Self::RefreshCw,
        Self::SquarePen,
        Self::Sun,
        Self::Target,
        Self::TextSelect,
        Self::Trash2,
        Self::Type,
        Self::FontSettings,
        Self::X,
    ];

    fn asset(self) -> (&'static str, &'static [u8]) {
        match self {
            Self::SelectionCopy => ("selection-copy", include_bytes!("../../../../assets/reader-icons/copy.svg")),
            Self::SelectionHighlight => ("selection-underline", include_bytes!("../../../../assets/reader-icons/underline.svg")),
            Self::SelectionNote => ("selection-thought", include_bytes!("../../../../assets/reader-icons/thought.svg")),
            Self::SelectionRemoveHighlight => ("selection-remove-underline", include_bytes!("../../../../assets/reader-icons/remove-underline.svg")),
            Self::SelectionAi => ("selection-ai", include_bytes!("../../../../assets/reader-icons/ai.svg")),

            Self::AlertCircle => asset!("alert-circle"),
            Self::AtSign => asset!("at-sign"),
            Self::BookOpen => asset!("book-open"),
            Self::StandardTheme => asset!("standard-theme"),
            Self::UserTheme => asset!("user-theme"),
            Self::SingleColumn => asset!("single-column"),
            Self::DoubleColumn => asset!("double-column"),
            Self::ScrollPage => asset!("scroll-page"),
            Self::Check => asset!("check"),
            Self::BookText => asset!("book-text"),
            Self::Bot => asset!("bot"),
            Self::BrainCircuit => asset!("brain-circuit"),
            Self::CheckCircle => asset!("check-circle"),
            Self::CircleArrowRight => asset!("circle-arrow-right"),
            Self::CircleHelp => asset!("circle-help"),
            Self::ChevronDown => asset!("chevron-down"),
            Self::ChevronLeft => asset!("chevron-left"),
            Self::ChevronRight => asset!("chevron-right"),
            Self::Cloud => asset!("cloud"),
            Self::Copy => asset!("copy"),
            Self::ExternalLink => asset!("external-link"),
            Self::Eye => asset!("eye"),
            Self::File => asset!("file"),
            Self::Footnote => asset!("footnote"),
            Self::Folder => asset!("folder"),
            Self::FolderOpen => asset!("folder-open"),
            Self::FolderMove => asset!("folder-move"),
            Self::Globe => asset!("globe"),
            Self::Highlighter => asset!("highlighter"),
            Self::Info => asset!("info"),
            Self::Keyboard => asset!("keyboard"),
            Self::Languages => asset!("languages"),
            Self::Library => asset!("library"),
            Self::GridView => asset!("grid-view"),
            Self::ListFilter => asset!("list-filter"),
            Self::ListView => asset!("list-view"),
            Self::ListTree => asset!("list-tree"),
            Self::WandSparkles => asset!("wand-sparkles"),
            Self::Mail => asset!("mail"),
            Self::Chart => asset!("chart-column"),
            Self::ReadingStats => asset!("reading-stats"),
            Self::Torto => asset!("torto"),
            Self::Table => asset!("table"),
            Self::Maximize2 => asset!("maximize-2"),
            Self::Menu => asset!("menu"),
            Self::MessageCircle => asset!("message-circle"),
            Self::MessageCircleQuestion => asset!("message-circle-question"),
            Self::MessageSquarePlus => asset!("message-square-plus"),
            Self::MessageSquareText => asset!("message-square-text"),
            Self::Minimize2 => asset!("minimize-2"),
            Self::Minus => asset!("minus"),
            Self::Monitor => asset!("monitor"),
            Self::Moon => asset!("moon"),
            Self::PanelLeft { open: true } => asset!("panel-left"),
            Self::PanelLeft { open: false } => asset!("panel-left-closed"),
            Self::PanelRight { open: true } => asset!("panel-right"),
            Self::PanelRight { open: false } => asset!("panel-right-closed"),
            Self::Pencil => asset!("pencil"),
            Self::Pin => asset!("pin"),
            Self::PinOff => asset!("pin-off"),
            Self::Plus => asset!("plus"),
            Self::RefreshCw => asset!("refresh-cw"),
            Self::ScanText => asset!("scan-text"),
            Self::Search => asset!("search"),
            Self::Send => asset!("send"),
            Self::Server => asset!("server"),
            Self::Settings => asset!("settings"),
            Self::SquarePen => asset!("square-pen"),
            Self::Sun => asset!("sun"),
            Self::Target => asset!("target"),
            Self::TextSelect => asset!("text-select"),
            Self::Trash2 => asset!("trash-2"),
            Self::Type => asset!("type"),
            Self::FontSettings => asset!("font-settings"),
            Self::X => asset!("x"),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        self.asset().0
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct IconWidget {
    glyph: Icon,
    size: f32,
    color: Option<Color32>,
}

impl IconWidget {
    pub(crate) const fn new(glyph: Icon) -> Self {
        Self {
            glyph,
            size: 17.0,
            color: None,
        }
    }

    pub(crate) const fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub(crate) const fn color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }
}

impl Widget for IconWidget {
    fn ui(self, ui: &mut Ui) -> Response {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(self.size), Sense::hover());
        if ui.is_rect_visible(rect) {
            paint_icon(
                ui,
                rect,
                self.glyph,
                self.color.unwrap_or_else(|| ui.visuals().text_color()),
            );
        }
        response.widget_info(|| {
            WidgetInfo::labeled(Role::Image, ui.is_enabled(), self.glyph.name())
        });
        response
    }
}

pub(crate) fn paint_icon(ui: &Ui, rect: Rect, glyph: Icon, color: Color32) {
    paint_icon_rotated(ui, rect, glyph, color, 0.0);
}

pub(crate) fn paint_icon_rotated(ui: &Ui, rect: Rect, glyph: Icon, color: Color32, angle: f32) {
    let (name, bytes) = glyph.asset();
    let mut image = egui::Image::from_bytes(format!("bytes://lucide/{name}.svg"), bytes)
        .fit_to_exact_size(rect.size())
        .texture_options(egui::TextureOptions::LINEAR)
        .show_loading_spinner(false)
        .tint(color);
    if angle != 0.0 {
        image = image.rotate(angle, egui::Vec2::splat(0.5));
    }
    image.paint_at(ui, rect);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_selected_lucide_assets_are_valid_tintable_svgs() {
        let options = resvg::usvg::Options::default();
        for glyph in Icon::ALL {
            let (name, bytes) = glyph.asset();
            assert!(
                !bytes
                    .windows(b"currentColor".len())
                    .any(|value| value == b"currentColor"),
                "{name} must use a tintable concrete source color"
            );
            resvg::usvg::Tree::from_data(bytes, &options)
                .unwrap_or_else(|error| panic!("invalid {name}.svg: {error}"));
        }
    }
}
