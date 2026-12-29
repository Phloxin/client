//! What surrounds the messages: drafts and the composer's state, pending files, the picture viewer,
//! desktop notifications and the icon, the bell and the inbox, sounds, idle time, the traffic log,
//! bookmarks and invites. Plain data and pure functions: no I/O and no clock, the time comes in as
//! an argument, and what is to be done outside goes out as data.

mod attachments;
mod attention;
mod bookmarks;
mod center;
mod composer;
mod dm;
mod drafts;
mod gallery;
mod idle;
mod invite;
mod notify;
mod popups;
mod presence;
mod sounds;
mod traffic;

#[cfg(test)]
mod tests;

pub use attachments::{
    DESCRIPTION_COUNTER_PERCENT, Fit, LONG_TEXT_NAME, NewFile, PendingFile, PendingFiles,
    PreviewKind, Rejected, TEXT_PREVIEW_BYTES, Usage, attachment_usage,
    check_attachment_description, check_attachment_name, composer_kind, extension_label,
    file_extension, fit_attachments, fit_name, format_bytes, move_attachment, pasted_image_name,
    preview_is_truncated, preview_kind, rejection_notice, show_description_counter,
    split_file_name,
};
pub use attention::{Attention, AttentionEffect, BADGE_MAX, BADGE_PLUS_ABOVE, badge_label};
pub use bookmarks::{BOOKMARK_REQUIRED, BookmarkFile, BookmarkForm, Bookmarks};
pub use center::{
    Alert, AlertKind, BELL_MAX, Bell, Inbox, InboxMessage, Notice, TOAST_MS, Waiting,
};
pub use composer::{
    Composer, EditCheck, Outgoing, ReplyTarget, SendCheck, can_delete, can_delete_with, can_edit,
    message_too_long, paste_too_long, wire_text,
};
pub use dm::{dm_display_name, dm_others, dm_with, in_call_text};
pub use drafts::{
    DRAFT_MAX_AGE_MS, DRAFT_WRITE_DELAY_MS, Draft, DraftFile, DraftStore, Drafts, MAX_DRAFT_CHARS,
    MAX_DRAFTS, MAX_SCOPE_CHARS, MAX_SCOPES, bound_drafts, bound_scopes, draft_scope, load_drafts,
    put_draft, remove_draft,
};
pub use gallery::{
    GalleryCursor, GalleryEmbed, GalleryItem, GalleryMessage, PRELOAD_MAX_BYTES, Step,
    feed_gallery, gallery_items, gallery_step, same_items, should_preload,
};
pub use idle::{
    AutoIdle, DEFAULT_IDLE_MINUTES, IDLE_POLL_INTERVAL_MS, IdleSettings, IdleTick,
    MAX_IDLE_MINUTES, MIN_IDLE_MINUTES, PRESENCE_RETRY_MS, VoiceActivity, idle_seconds_with_voice,
    valid_idle_minutes,
};
pub use invite::{
    Invite, format_reset_code, invite_field, invite_link, normalize_code, parse_invite,
};
pub use notify::{
    Desktop, DesktopEffect, GateContext, GateDecision, KEY_MAX, LIVE_MAX, NOTIFICATION_BODY_MAX,
    NOTIFICATION_TITLE_MAX, Notifier, NotifyEffect, ShowResult, TEST_NOTE_MS, check_notification,
    held_by, os_notify_decision, test_note,
};
pub use popups::{
    Arrival, ArrivalKind, CONNECTION_KEY, JOINED_KEY, LAST_POLLS_MAX, MESSAGE_FRESH_MS,
    NOTIFIED_MAX, NotifiedIds, POKE_FRESH_MS, PollMemory, Popup, PopupContext, PopupTarget,
    REMOVED_KEY, ShownChats, call_popup, call_popup_key, channel_popup_keys, click_destination,
    connection_lost_popup, group_dm_name, joined_channel_popup, message_popup, removed_popup,
    stream_popup,
};
pub use presence::{
    NOT_CONNECTED_PRESENCE, STATUS_MESSAGE_MAX, check_status_message, status_label,
};
pub use sounds::{
    LEAVER_MEMORY_MS, MessageSound, RecentLeavers, banner_shown, cue_allowed, cue_for_channel_edit,
    cue_for_message, cue_for_own_removal, cue_for_own_status, cue_for_removal, cue_for_sent,
    error_cue, silenced_by_dnd,
};
pub use traffic::{TRAFFIC_MAX, TrafficAction, TrafficEntry, TrafficLog, TrafficSubject};
