// Per-sink video view roles and minimal `ConfigureSink` diffs.
//
// Each watched video sink is assigned a `ViewRole` based on how the UI displays it (focused,
// grid tile, thumbnail strip, or hidden/off-screen). `sink_config_for_view_role` maps that role
// and the sink's advertised simulcast/SVC layer capabilities to pause, priority, and preferred
// layers, and `sink_config_changes` emits only the fields that differ from what was last asked
// of the SFU.

use std::{collections::HashMap, num::NonZeroU8};

pub use pylon_call_api::ViewRole;
use pylon_media::SinkId;
use pylon_voice_signal::{SinkConfig, SinkLayers};
use serde_json::Value;

/// Priority for the focused video sink so it gets first claim on a constrained downlink.
pub const FOCUSED_SINK_PRIORITY: NonZeroU8 = NonZeroU8::new(2).unwrap();

/// Priority for non-focused visible video sinks.
pub const DEFAULT_SINK_PRIORITY: NonZeroU8 = NonZeroU8::new(1).unwrap();

/// Maximum spatial and temporal layer indices supported by a sink's RTP parameters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerCapabilities {
    pub max_spatial: u8,
    pub max_temporal: u8,
}

impl LayerCapabilities {
    pub fn is_selectable(self) -> bool {
        self.max_spatial > 0 || self.max_temporal > 0
    }
}

/// Parses simulcast encoding count and `scalabilityMode` (`L<S>T<T>` / `S<S>T<T>`) from a `Sink`
/// answer's `rtp_parameters`.
pub fn sink_layer_capabilities(rtp_parameters: &Value) -> LayerCapabilities {
    let Some(encodings) = rtp_parameters.get("encodings").and_then(Value::as_array) else {
        return LayerCapabilities::default();
    };
    let mut max_spatial: u8 = encodings.len().saturating_sub(1).min(u8::MAX as usize) as u8;
    let mut max_temporal: u8 = 0;
    for encoding in encodings {
        if let Some(mode) = encoding.get("scalabilityMode").and_then(Value::as_str)
            && let Some((s, t)) = parse_scalability_mode(mode)
        {
            max_spatial = max_spatial.max(s.saturating_sub(1));
            max_temporal = max_temporal.max(t.saturating_sub(1));
        }
    }
    LayerCapabilities {
        max_spatial,
        max_temporal,
    }
}

fn parse_scalability_mode(mode: &str) -> Option<(u8, u8)> {
    let bytes = mode.as_bytes();
    if bytes.len() < 4 || !matches!(bytes[0], b'L' | b'S') {
        return None;
    }
    let rest = &mode[1..];
    let t_pos = rest.find('T')?;
    let s_str = &rest[..t_pos];
    let after_t = &rest[t_pos + 1..];
    let t_digits_len = after_t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if s_str.is_empty() || t_digits_len == 0 {
        return None;
    }
    let s: u8 = s_str.parse().ok()?;
    let t: u8 = after_t[..t_digits_len].parse().ok()?;
    if s == 0 || t == 0 {
        return None;
    }
    Some((s, t))
}

/// Computes the desired `SinkConfig` for a video sink in `role`.
///
/// `Hidden` only sets `paused: true`, leaving layers and priority unspecified so the next visible
/// role restores whatever layers it asks for.
pub fn sink_config_for_view_role(role: ViewRole, caps: LayerCapabilities) -> SinkConfig {
    if role == ViewRole::Hidden {
        return SinkConfig {
            paused: Some(true),
            priority: None,
            layers: None,
        };
    }
    let layers = caps.is_selectable().then(|| match role {
        ViewRole::Thumbnail => SinkLayers {
            spatial: 0,
            temporal: Some(0),
        },
        ViewRole::Grid => SinkLayers {
            spatial: caps.max_spatial.min(1),
            temporal: Some(caps.max_temporal),
        },
        ViewRole::Focused => SinkLayers {
            spatial: caps.max_spatial,
            temporal: Some(caps.max_temporal),
        },
        ViewRole::Hidden => unreachable!(),
    });
    let priority = if role == ViewRole::Focused {
        FOCUSED_SINK_PRIORITY
    } else {
        DEFAULT_SINK_PRIORITY
    };
    SinkConfig {
        paused: Some(false),
        priority: Some(priority),
        layers,
    }
}

/// Returns a `SinkConfig` carrying only the fields of `desired` that differ from `current`, or
/// `None` when nothing needs to be sent.
pub fn sink_config_changes(current: &SinkConfig, desired: &SinkConfig) -> Option<SinkConfig> {
    let mut changes = SinkConfig::default();
    let mut any = false;
    if desired.paused.is_some() && desired.paused != current.paused {
        changes.paused = desired.paused;
        any = true;
    }
    if desired.priority.is_some() && desired.priority != current.priority {
        changes.priority = desired.priority;
        any = true;
    }
    if desired.layers.is_some() && desired.layers != current.layers {
        changes.layers = desired.layers;
        any = true;
    }
    any.then_some(changes)
}

/// Merges `changes` into `current` in place so subsequent diffs reflect what was sent.
pub fn apply_sink_config(current: &mut SinkConfig, changes: &SinkConfig) {
    if changes.paused.is_some() {
        current.paused = changes.paused;
    }
    if changes.priority.is_some() {
        current.priority = changes.priority;
    }
    if changes.layers.is_some() {
        current.layers = changes.layers;
    }
}

/// Builds a per-sink `ViewRole` map from a focus target and list of visible sinks.
pub fn roles_from_focus_and_visible(
    focused: Option<SinkId>,
    visible: &[SinkId],
    all_sinks: &[SinkId],
) -> HashMap<SinkId, ViewRole> {
    let mut map = HashMap::with_capacity(all_sinks.len());
    for &sink in all_sinks {
        let role = if Some(sink) == focused {
            ViewRole::Focused
        } else if visible.contains(&sink) {
            if focused.is_none() {
                ViewRole::Grid
            } else {
                ViewRole::Thumbnail
            }
        } else {
            ViewRole::Hidden
        };
        map.insert(sink, role);
    }
    map
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_simulcast_and_svc_layer_capabilities() {
        let single = json!({ "encodings": [{ "ssrc": 1 }] });
        assert_eq!(
            sink_layer_capabilities(&single),
            LayerCapabilities {
                max_spatial: 0,
                max_temporal: 0
            }
        );

        let simulcast_h264 = json!({
            "encodings": [
                { "ssrc": 1, "scalabilityMode": "L2T3" }
            ]
        });
        assert_eq!(
            sink_layer_capabilities(&simulcast_h264),
            LayerCapabilities {
                max_spatial: 1,
                max_temporal: 2
            }
        );

        let svc_vp9 = json!({
            "encodings": [
                { "ssrc": 1, "scalabilityMode": "L3T3_KEY" }
            ]
        });
        assert_eq!(
            sink_layer_capabilities(&svc_vp9),
            LayerCapabilities {
                max_spatial: 2,
                max_temporal: 2
            }
        );

        let two_encodings = json!({
            "encodings": [{ "ssrc": 1 }, { "ssrc": 2 }]
        });
        assert_eq!(
            sink_layer_capabilities(&two_encodings),
            LayerCapabilities {
                max_spatial: 1,
                max_temporal: 0
            }
        );
    }

    #[test]
    fn view_roles_map_to_expected_pause_priority_and_layers() {
        let svc = LayerCapabilities {
            max_spatial: 2,
            max_temporal: 2,
        };
        assert_eq!(
            sink_config_for_view_role(ViewRole::Focused, svc),
            SinkConfig {
                paused: Some(false),
                priority: Some(FOCUSED_SINK_PRIORITY),
                layers: Some(SinkLayers {
                    spatial: 2,
                    temporal: Some(2)
                }),
            }
        );
        assert_eq!(
            sink_config_for_view_role(ViewRole::Grid, svc),
            SinkConfig {
                paused: Some(false),
                priority: Some(DEFAULT_SINK_PRIORITY),
                layers: Some(SinkLayers {
                    spatial: 1,
                    temporal: Some(2)
                }),
            }
        );
        assert_eq!(
            sink_config_for_view_role(ViewRole::Thumbnail, svc),
            SinkConfig {
                paused: Some(false),
                priority: Some(DEFAULT_SINK_PRIORITY),
                layers: Some(SinkLayers {
                    spatial: 0,
                    temporal: Some(0)
                }),
            }
        );
        assert_eq!(
            sink_config_for_view_role(ViewRole::Hidden, svc),
            SinkConfig {
                paused: Some(true),
                priority: None,
                layers: None,
            }
        );

        // Single-layer stream omits layers field entirely.
        let single = LayerCapabilities::default();
        assert_eq!(
            sink_config_for_view_role(ViewRole::Grid, single),
            SinkConfig {
                paused: Some(false),
                priority: Some(DEFAULT_SINK_PRIORITY),
                layers: None,
            }
        );
    }

    #[test]
    fn sink_config_changes_only_emits_changed_fields() {
        let mut current = SinkConfig {
            paused: Some(true),
            priority: None,
            layers: None,
        };
        // Staying hidden while already paused sends nothing.
        assert_eq!(
            sink_config_changes(
                &current,
                &sink_config_for_view_role(ViewRole::Hidden, LayerCapabilities::default())
            ),
            None
        );

        let caps = LayerCapabilities {
            max_spatial: 2,
            max_temporal: 2,
        };
        let grid = sink_config_for_view_role(ViewRole::Grid, caps);
        let diff = sink_config_changes(&current, &grid).unwrap();
        assert_eq!(diff, grid);
        apply_sink_config(&mut current, &diff);

        // Re-applying identical role sends nothing.
        assert_eq!(sink_config_changes(&current, &grid), None);

        // Switching from Grid to Focused only changes priority and spatial layer.
        let focused = sink_config_for_view_role(ViewRole::Focused, caps);
        assert_eq!(
            sink_config_changes(&current, &focused),
            Some(SinkConfig {
                paused: None,
                priority: Some(FOCUSED_SINK_PRIORITY),
                layers: Some(SinkLayers {
                    spatial: 2,
                    temporal: Some(2)
                }),
            })
        );
    }

    #[test]
    fn roles_from_focus_and_visible_assigns_grid_or_thumbnail_correctly() {
        let all = [SinkId(1), SinkId(2), SinkId(3)];
        let grid = roles_from_focus_and_visible(None, &[SinkId(1), SinkId(2)], &all);
        assert_eq!(grid[&SinkId(1)], ViewRole::Grid);
        assert_eq!(grid[&SinkId(2)], ViewRole::Grid);
        assert_eq!(grid[&SinkId(3)], ViewRole::Hidden);

        let spotlight =
            roles_from_focus_and_visible(Some(SinkId(1)), &[SinkId(1), SinkId(2)], &all);
        assert_eq!(spotlight[&SinkId(1)], ViewRole::Focused);
        assert_eq!(spotlight[&SinkId(2)], ViewRole::Thumbnail);
        assert_eq!(spotlight[&SinkId(3)], ViewRole::Hidden);
    }
}
