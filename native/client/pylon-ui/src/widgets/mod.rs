pub mod button;
pub mod context_menu;
pub mod key_capture;
pub mod modal;
pub mod scrollbar;
pub mod select;
pub mod slider;
pub mod text_input;
pub mod toggle;
pub mod tooltip;

pub use button::{Button, ButtonModel, ButtonSize, ButtonVariant, IconButton};
pub use context_menu::{ContextMenu, ContextMenuModel, MenuAnchor, MenuEntry};
pub use key_capture::{KeyCapture, KeyCaptureModel, KeyCaptureOutcome};
pub use modal::{Modal, ModalModel};
pub use scrollbar::{Scrollbar, ScrollbarModel};
pub use select::{Select, SelectModel, SelectOption};
pub use slider::{Slider, SliderModel, SliderStyle};
pub use text_input::{TextInput, TextInputModel};
pub use toggle::{SegmentedChoice, SegmentedChoiceModel, SegmentedOption, Toggle, ToggleModel};
pub use tooltip::{Popover, PylonTooltipExt, TOOLTIP_DELAY, TooltipView};

/// Registers all widget key bindings on `cx`.
pub fn register_key_bindings(cx: &mut gpui::App) {
    text_input::register_key_bindings(cx);
}
