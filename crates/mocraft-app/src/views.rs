//! Detached view registry, brush presets, modal focus rules, and accessibility state.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const DETACHED_VIEW_EVENT: &str = "mocraft-doc-sync";
pub const A11Y_EVENT: &str = "mocraft-a11y-changed";
pub const DETACHED_LABEL_PREFIX: &str = "doc-view-";
pub const MAX_DETACHED_VIEWS: usize = 4;
pub const MAX_LAYER_NAME_LEN: usize = 64;

/// Managed coordinator for secondary document views and live accessibility state.
#[derive(Default)]
pub struct ViewState(pub Mutex<ViewTracker>);

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSyncPayload {
    pub revision: u64,
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionedFrame {
    pub revision: u64,
    pub title: String,
    #[serde(flatten)]
    pub frame: crate::engine::Frame,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetachedViewInfo {
    pub label: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrushPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub radius: f32,
    pub hardness: f32,
    pub opacity: f32,
    pub blend: &'static str,
}

pub fn brush_presets() -> Vec<BrushPreset> {
    vec![
        BrushPreset {
            id: "fine-pen",
            name: "Fine Pen",
            description: "Crisp hairline for contours and line art",
            radius: 1.5,
            hardness: 1.0,
            opacity: 1.0,
            blend: "normal",
        },
        BrushPreset {
            id: "ink-brush",
            name: "Ink Brush",
            description: "Balanced opaque round brush",
            radius: 4.0,
            hardness: 0.9,
            opacity: 1.0,
            blend: "normal",
        },
        BrushPreset {
            id: "soft-shader",
            name: "Soft Shader",
            description: "Feathered edge for smooth gradients and shading",
            radius: 14.0,
            hardness: 0.25,
            opacity: 0.45,
            blend: "normal",
        },
        BrushPreset {
            id: "hard-round",
            name: "Hard Round",
            description: "Full-width blocking brush for flat shapes",
            radius: 18.0,
            hardness: 1.0,
            opacity: 1.0,
            blend: "normal",
        },
        BrushPreset {
            id: "multiply-wash",
            name: "Multiply Wash",
            description: "Translucent darkening glaze for shadow passes",
            radius: 16.0,
            hardness: 0.35,
            opacity: 0.35,
            blend: "multiply",
        },
        BrushPreset {
            id: "screen-glow",
            name: "Screen Highlight",
            description: "Additive lightening pass for highlights",
            radius: 12.0,
            hardness: 0.2,
            opacity: 0.4,
            blend: "screen",
        },
        BrushPreset {
            id: "soft-eraser",
            name: "Soft Eraser",
            description: "Feathered erasing for gentle cleanup",
            radius: 12.0,
            hardness: 0.3,
            opacity: 0.65,
            blend: "erase",
        },
    ]
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessibilityState {
    pub active_tool: String,
    pub active_layer_name: String,
    pub layer_count: usize,
    pub active_modal: Option<String>,
    pub selection_active: bool,
    pub detached_views: usize,
    pub reduced_motion: bool,
    pub high_contrast: bool,
    pub focus_target: String,
    pub announcement: String,
    pub revision: u64,
}

impl Default for AccessibilityState {
    fn default() -> Self {
        Self {
            active_tool: "brush".to_owned(),
            active_layer_name: String::new(),
            layer_count: 1,
            active_modal: None,
            selection_active: false,
            detached_views: 0,
            reduced_motion: false,
            high_contrast: false,
            focus_target: "canvas".to_owned(),
            announcement: "Ready".to_owned(),
            revision: 0,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct A11yUpdate {
    pub active_tool: Option<String>,
    pub active_layer_name: Option<String>,
    pub layer_count: Option<usize>,
    /// Outer Option distinguishes omitted from explicit null (closing a modal).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub active_modal: Option<Option<String>>,
    pub selection_active: Option<bool>,
    pub reduced_motion: Option<bool>,
    pub high_contrast: Option<bool>,
    pub focus_target: Option<String>,
    pub announcement: Option<String>,
}

mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn deserialize<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
    where
        T: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Some)
    }

    pub fn serialize<T, S>(value: &Option<Option<T>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        T: Serialize,
        S: Serializer,
    {
        match value {
            Some(inner) => inner.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }
}

#[derive(Debug, Default)]
pub struct ViewTracker {
    revision: u64,
    next_view_id: u64,
    detached: Vec<DetachedViewInfo>,
    a11y: AccessibilityState,
}

impl ViewTracker {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn bump_revision(
        &mut self,
        kind: &str,
        width: u32,
        height: u32,
        title: &str,
    ) -> DocumentSyncPayload {
        self.revision = self.revision.saturating_add(1);
        DocumentSyncPayload {
            revision: self.revision,
            kind: kind.to_owned(),
            width,
            height,
            title: title.to_owned(),
        }
    }

    pub fn reserve_detached_label(&mut self) -> Result<String, String> {
        if self.detached.len() >= MAX_DETACHED_VIEWS {
            return Err(format!(
                "maximum of {MAX_DETACHED_VIEWS} detached views already open"
            ));
        }
        self.next_view_id = self.next_view_id.saturating_add(1);
        Ok(format!("{DETACHED_LABEL_PREFIX}{}", self.next_view_id))
    }

    pub fn register_detached(&mut self, label: String, title: String) -> DetachedViewInfo {
        if let Some(existing) = self.detached.iter_mut().find(|view| view.label == label) {
            existing.title = title;
            return existing.clone();
        }
        let info = DetachedViewInfo { label, title };
        self.detached.push(info.clone());
        self.a11y.detached_views = self.detached.len();
        self.a11y.revision = self.a11y.revision.saturating_add(1);
        info
    }

    pub fn unregister_detached(&mut self, label: &str) -> bool {
        let before = self.detached.len();
        self.detached.retain(|view| view.label != label);
        let removed = self.detached.len() != before;
        if removed {
            self.a11y.detached_views = self.detached.len();
            self.a11y.revision = self.a11y.revision.saturating_add(1);
        }
        removed
    }

    pub fn detached_views(&self) -> Vec<DetachedViewInfo> {
        self.detached.clone()
    }

    pub fn accessibility_state(&self) -> AccessibilityState {
        self.a11y.clone()
    }

    pub fn apply_a11y_update(&mut self, update: A11yUpdate) -> (AccessibilityState, bool) {
        let mut changed = false;
        if let Some(tool) = update.active_tool
            && self.a11y.active_tool != tool
        {
            self.a11y.active_tool = tool;
            changed = true;
        }
        if let Some(layer_name) = update.active_layer_name
            && self.a11y.active_layer_name != layer_name
        {
            self.a11y.active_layer_name = layer_name;
            changed = true;
        }
        if let Some(count) = update.layer_count
            && self.a11y.layer_count != count
        {
            self.a11y.layer_count = count;
            changed = true;
        }
        if let Some(modal) = update.active_modal
            && self.a11y.active_modal != modal
        {
            self.a11y.active_modal = modal;
            changed = true;
        }
        if let Some(selected) = update.selection_active
            && self.a11y.selection_active != selected
        {
            self.a11y.selection_active = selected;
            changed = true;
        }
        if let Some(reduced) = update.reduced_motion
            && self.a11y.reduced_motion != reduced
        {
            self.a11y.reduced_motion = reduced;
            changed = true;
        }
        if let Some(contrast) = update.high_contrast
            && self.a11y.high_contrast != contrast
        {
            self.a11y.high_contrast = contrast;
            changed = true;
        }
        if let Some(focus) = update.focus_target
            && self.a11y.focus_target != focus
        {
            self.a11y.focus_target = focus;
            changed = true;
        }
        if let Some(message) = update.announcement
            && self.a11y.announcement != message
        {
            self.a11y.announcement = message;
            changed = true;
        }
        if self.a11y.detached_views != self.detached.len() {
            self.a11y.detached_views = self.detached.len();
            changed = true;
        }
        if changed {
            self.a11y.revision = self.a11y.revision.saturating_add(1);
        }
        (self.a11y.clone(), changed)
    }
}

/// Returns true when a detached view should pull a fresh frame from the engine.
pub fn should_refresh_view(known_revision: u64, incoming_revision: u64) -> bool {
    incoming_revision > known_revision
}

/// Trim and validate a layer name entered in the layer properties modal.
pub fn validate_layer_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("layer name cannot be empty".to_owned());
    }
    if trimmed.chars().count() > MAX_LAYER_NAME_LEN {
        return Err(format!(
            "layer name must be at most {MAX_LAYER_NAME_LEN} characters"
        ));
    }
    Ok(trimmed.to_owned())
}

/// Compute the next focusable index inside a modal focus trap.
/// Returns `None` when the modal contains no focusable controls.
#[cfg(test)]
fn trap_focus_index(current: isize, count: usize, shift: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let last = count - 1;
    if shift {
        if current <= 0 || current as usize >= count {
            Some(last)
        } else {
            Some(current as usize - 1)
        }
    } else if current < 0 || current as usize >= last {
        Some(0)
    } else {
        Some(current as usize + 1)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusRestoreTarget {
    Opener,
    Fallback,
    None,
}

/// Pick where focus returns after closing a modal dialog.
#[cfg(test)]
fn resolve_focus_restore(
    has_opener: bool,
    opener_connected: bool,
    has_fallback: bool,
) -> FocusRestoreTarget {
    if has_opener && opener_connected {
        FocusRestoreTarget::Opener
    } else if has_fallback {
        FocusRestoreTarget::Fallback
    } else {
        FocusRestoreTarget::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_view_labels_respect_limit_and_cleanup() {
        let mut tracker = ViewTracker::default();
        let mut labels = Vec::new();
        for index in 1..=MAX_DETACHED_VIEWS {
            let label = tracker.reserve_detached_label().expect("slot available");
            assert_eq!(label, format!("{DETACHED_LABEL_PREFIX}{index}"));
            tracker.register_detached(label.clone(), format!("View {index}"));
            labels.push(label);
        }
        assert_eq!(tracker.detached_views().len(), MAX_DETACHED_VIEWS);
        assert_eq!(
            tracker.accessibility_state().detached_views,
            MAX_DETACHED_VIEWS
        );
        assert!(tracker.reserve_detached_label().is_err());

        assert!(tracker.unregister_detached(&labels[0]));
        assert!(!tracker.unregister_detached("doc-view-missing"));
        assert_eq!(
            tracker.accessibility_state().detached_views,
            MAX_DETACHED_VIEWS - 1
        );
        let next = tracker.reserve_detached_label().expect("reopened slot");
        assert!(next.starts_with(DETACHED_LABEL_PREFIX));
    }

    #[test]
    fn sync_revision_advances_monotonically() {
        let mut tracker = ViewTracker::default();
        assert!(!should_refresh_view(0, 0));
        let first = tracker.bump_revision("stroke", 1280, 800, "Sketch");
        assert_eq!(first.revision, 1);
        assert!(should_refresh_view(0, first.revision));
        assert!(!should_refresh_view(1, first.revision));
        let second = tracker.bump_revision("layer", 1280, 800, "Sketch");
        assert_eq!(second.revision, 2);
        assert!(should_refresh_view(first.revision, second.revision));
    }

    #[test]
    fn a11y_updates_track_changes_and_clear_modal_on_null() {
        let mut tracker = ViewTracker::default();
        let (initial, changed) = tracker.apply_a11y_update(A11yUpdate::default());
        assert!(!changed);
        assert_eq!(initial.revision, 0);

        let (opened, changed) = tracker.apply_a11y_update(A11yUpdate {
            active_modal: Some(Some("layer-props".to_owned())),
            active_tool: Some("fill".to_owned()),
            reduced_motion: Some(true),
            ..A11yUpdate::default()
        });
        assert!(changed);
        assert_eq!(opened.active_modal.as_deref(), Some("layer-props"));
        assert_eq!(opened.active_tool, "fill");
        assert!(opened.reduced_motion);
        assert_eq!(opened.revision, 1);

        let (unchanged, changed) = tracker.apply_a11y_update(A11yUpdate {
            active_tool: Some("fill".to_owned()),
            ..A11yUpdate::default()
        });
        assert!(!changed);
        assert_eq!(unchanged.revision, 1);
        assert_eq!(unchanged.active_modal.as_deref(), Some("layer-props"));

        let closed_payload: A11yUpdate =
            serde_json::from_str(r#"{"activeModal":null}"#).expect("parse null modal");
        let (closed, changed) = tracker.apply_a11y_update(closed_payload);
        assert!(changed);
        assert_eq!(closed.active_modal, None);
        assert_eq!(closed.revision, 2);
    }

    #[test]
    fn layer_name_validation_trims_and_bounds() {
        assert_eq!(validate_layer_name("  Ink  "), Ok("Ink".to_owned()));
        assert!(validate_layer_name("   ").is_err());
        assert!(validate_layer_name(&"a".repeat(MAX_LAYER_NAME_LEN + 1)).is_err());
        assert_eq!(
            validate_layer_name(&"b".repeat(MAX_LAYER_NAME_LEN)).map(|s| s.len()),
            Ok(MAX_LAYER_NAME_LEN)
        );
    }

    #[test]
    fn focus_trap_wraps_forward_and_backward() {
        assert_eq!(trap_focus_index(0, 0, false), None);
        assert_eq!(trap_focus_index(0, 3, false), Some(1));
        assert_eq!(trap_focus_index(2, 3, false), Some(0));
        assert_eq!(trap_focus_index(-1, 3, false), Some(0));
        assert_eq!(trap_focus_index(0, 3, true), Some(2));
        assert_eq!(trap_focus_index(2, 3, true), Some(1));
        assert_eq!(trap_focus_index(-1, 3, true), Some(2));
        assert_eq!(trap_focus_index(0, 1, false), Some(0));
        assert_eq!(trap_focus_index(0, 1, true), Some(0));
    }

    #[test]
    fn focus_restore_falls_back_when_opener_is_gone() {
        assert_eq!(
            resolve_focus_restore(true, true, true),
            FocusRestoreTarget::Opener
        );
        assert_eq!(
            resolve_focus_restore(true, false, true),
            FocusRestoreTarget::Fallback
        );
        assert_eq!(
            resolve_focus_restore(false, false, true),
            FocusRestoreTarget::Fallback
        );
        assert_eq!(
            resolve_focus_restore(true, false, false),
            FocusRestoreTarget::None
        );
    }

    #[test]
    fn brush_presets_stay_in_valid_bounds() {
        let presets = brush_presets();
        assert!(!presets.is_empty());
        for preset in presets {
            assert!(preset.radius > 0.0 && preset.radius <= 64.0);
            assert!((0.0..=1.0).contains(&preset.hardness));
            assert!((0.0..=1.0).contains(&preset.opacity));
            assert!(matches!(
                preset.blend,
                "normal" | "multiply" | "screen" | "erase"
            ));
        }
    }
}
