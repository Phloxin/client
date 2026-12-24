pub mod badge;
pub mod button;
pub mod context_menu;
pub mod cropper;
pub mod emoji_picker;
pub mod key_capture;
pub mod markdown_view;
pub mod modal;
pub mod multi_line_input;
pub mod scrollbar;
pub mod select;
pub mod slider;
pub mod tab_strip;
pub mod text_input;
pub mod toggle;
pub mod tooltip;
pub mod viewers;

pub use badge::{Badge, BadgePlace};
pub use button::{Button, ButtonModel, ButtonSize, ButtonVariant, IconButton};
pub use context_menu::{ContextMenu, ContextMenuModel, MenuAnchor, MenuEntry};
pub use cropper::{Crop, Cropper};
pub use emoji_picker::{EMOJI_PICKER_HEIGHT, EMOJI_PICKER_WIDTH, EmojiPicker, EmojiPickerEvent};
pub use key_capture::{KeyCapture, KeyCaptureModel, KeyCaptureOutcome};
pub use modal::{Modal, ModalModel};
pub use scrollbar::{Scrollbar, ScrollbarModel};
pub use select::{Select, SelectModel, SelectOption};
pub use slider::{Slider, SliderModel, SliderStyle};
pub use tab_strip::{TAB_STRIP_HEIGHT, TabCall, TabIcon, TabItem, TabKey, TabStrip, TabStripEvent};
pub use text_input::{TextInput, TextInputModel};
pub use toggle::{SegmentedChoice, SegmentedChoiceModel, SegmentedOption, Toggle, ToggleModel};
pub use tooltip::{Popover, PylonTooltipExt, TOOLTIP_DELAY, TooltipView};

/// Registers all widget key bindings on `cx`.
pub fn register_key_bindings(cx: &mut gpui::App) {
    text_input::register_key_bindings(cx);
    multi_line_input::register_key_bindings(cx);
    emoji_picker::register_key_bindings(cx);
}
