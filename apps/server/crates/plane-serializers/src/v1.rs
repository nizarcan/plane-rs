// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `plane.api.serializers.base.BaseSerializer`: the `/api/v1/` expansion map.
//!
//! v1's base is not the app's. Both honour `fields=`/`expand=`, but they differ
//! in four ways a handler has to know about
//! (`plane/api/serializers/base.py:26-141`):
//!
//! 1. `fields=` **removes** fields from `self.fields` (`:36-37`), before
//!    `expand=` runs. [`crate::FilterMode::RemoveFields`] carries that.
//! 2. `expand=` never injects. `if expand in self.fields` (`:85`) is the whole
//!    gate: a name that `fields=` removed, or that the serializer never had, is
//!    ignored, including a name in this map.
//! 3. The mapper has 14 names (`:98-113`), not the app's 22: no `assignees`,
//!    `labels`, `issue_cycle`, `issue_relation`, `issue_intake`,
//!    `issue_reactions`, `issue_link`, `sub_issues`, `issue_related`. It has
//!    `estimate_point`, which the app's does not.
//! 4. A name that is a field but **not** in the mapper is replaced by
//!    `getattr(instance, f"{expand}_id", None)` (`:139`).
//!
//! A mapper name resolves against the instance, not the serialized value
//! (`:121-136`):
//!
//! * a `models.Manager` renders `expansion[name](related, many=True).data`;
//! * a `models.Model` renders `expansion[name](related).data`;
//! * `None` stays `None` (the key keeps its position);
//! * anything else — an annotation, a `SerializerMethodField`, a missing
//!   reverse relation (which raises `RelatedObjectDoesNotExist`, an
//!   `AttributeError`) — leaves the value the serializer already produced.
//!
//! ## The `_id` fallback
//!
//! `getattr(instance, "<name>_id", None)` is the bare primary key when `<name>`
//! names a concrete relation on the instance, and `None` otherwise:
//!
//! * `?expand=member` on `ProjectMemberSerializer` → the member's UUID
//!   (`ProjectMember.member_id`);
//! * `?expand=name` on `WorkspaceLiteSerializer` → `null` (`Workspace` has no
//!   `name_id`);
//! * `?expand=project_id` on `IssueLiteSerializer` → `null`
//!   (`Issue.project_id_id` does not exist), even though `project_id` *is* a
//!   field.
//!
//! [`id_fallback`] is that value, so a handler resolves a non-mapper name with
//! `id_fallback(Some(pk))` or `id_fallback(None)` instead of guessing. Every
//! requested name must be resolved: [`crate::Expansions::write_injected`]
//! refuses an emitted base field without one rather than silently writing the
//! unexpanded value.
//!
//! Pinned by `tests/golden/serializers.jsonl` (`v1_issue_lite/expand_project_id`,
//! `v1_workspace_lite/expand_name`, `v1_workspace_lite/fields_and_expand`),
//! recorded from a real Django process by `tools/golden/serializers_record.py`.

use uuid::Uuid;

use crate::DrfError;
use crate::fields::DrfUuid;
use crate::ser::{DrfSerialize, FilterMode, RenderCtx};
use crate::value::DrfValue;
use crate::writer::DrfWriter;

/// v1's expansion mapper, in declaration order
/// (`plane/api/serializers/base.py:98-113`).
pub const V1_EXPANSION_MAPPER: &[(&str, &str)] = &[
    ("user", "plane.api.serializers.user.UserLiteSerializer"),
    (
        "workspace",
        "plane.api.serializers.workspace.WorkspaceLiteSerializer",
    ),
    (
        "project",
        "plane.api.serializers.project.ProjectLiteSerializer",
    ),
    (
        "default_assignee",
        "plane.api.serializers.user.UserLiteSerializer",
    ),
    (
        "project_lead",
        "plane.api.serializers.user.UserLiteSerializer",
    ),
    ("state", "plane.api.serializers.state.StateLiteSerializer"),
    (
        "created_by",
        "plane.api.serializers.user.UserLiteSerializer",
    ),
    (
        "updated_by",
        "plane.api.serializers.user.UserLiteSerializer",
    ),
    ("issue", "plane.api.serializers.issue.IssueSerializer"),
    ("actor", "plane.api.serializers.user.UserLiteSerializer"),
    ("owned_by", "plane.api.serializers.user.UserLiteSerializer"),
    ("members", "plane.api.serializers.user.UserLiteSerializer"),
    ("parent", "plane.api.serializers.issue.IssueLiteSerializer"),
    (
        "estimate_point",
        "plane.api.serializers.estimate.EstimatePointSerializer",
    ),
];

/// The serializer class `BaseSerializer.to_representation`'s `expansion` dict
/// returns for `name`, or `None` when `name` takes the `_id` fallback.
#[must_use]
pub fn expansion_serializer(name: &str) -> Option<&'static str> {
    V1_EXPANSION_MAPPER
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, serializer)| *serializer)
}

/// Whether `expand=name` resolves through the v1 mapper (and therefore through
/// the instance) rather than through [`id_fallback`].
#[must_use]
pub fn is_expansion_name(name: &str) -> bool {
    expansion_serializer(name).is_some()
}

/// `getattr(instance, f"{name}_id", None)` for a name that is not in the map.
///
/// `id` is `Some` only when `<name>` is a concrete relation on the instance
/// (a `ForeignKey`/`OneToOneField`, whose `<name>_id` attribute holds the
/// primary key). A field of any other kind — a `CharField`, the model's own
/// primary key, an annotation — has no `<name>_id`, so Django writes `null`.
#[must_use]
pub fn id_fallback(id: Option<Uuid>) -> DrfValue<'static> {
    match id {
        Some(id) => DrfValue::Uuid(id),
        None => DrfValue::Null,
    }
}

/// The request state `plane.api.serializers.user.UserLiteSerializer`'s
/// `_can_see_emails` reads (`plane/api/serializers/user.py:48-68`).
///
/// It is copyable and attached to [`RenderCtx`] so nested serializers inherit
/// it the way DRF's `BaseSerializer` forwards `context=self.context` to an
/// expansion serializer (`plane/api/serializers/base.py:120-127`).
///
/// `viewer_id` is `request.user.pk` when the caller is authenticated;
/// `others_email_visible` memoises `bool(slug) and not is_workspace_guest(...)`
/// for the request. `include_email` is the explicit opt-in callers without a
/// request (webhook payloads) pass. Without a context the answer is false:
/// fail closed, exactly as a missing `request` does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct V1Context {
    pub viewer_id: Option<Uuid>,
    pub others_email_visible: bool,
    pub include_email: bool,
}

impl V1Context {
    /// An authenticated viewer with the memoised workspace lookup already
    /// applied.
    #[must_use]
    pub const fn authenticated(viewer_id: Uuid, others_email_visible: bool) -> Self {
        Self {
            viewer_id: Some(viewer_id),
            others_email_visible,
            include_email: false,
        }
    }

    /// The `_can_see_emails(instance)` rule for one serialized user.
    #[must_use]
    pub fn can_see_emails(&self, instance_id: Uuid) -> bool {
        if self.include_email {
            return true;
        }
        let Some(viewer) = self.viewer_id else {
            return false;
        };
        viewer == instance_id || self.others_email_visible
    }
}

/// Whether a serializer rendered under `ctx` may include `instance_id`'s email
/// address.
#[must_use]
pub fn can_see_emails(ctx: &RenderCtx<'_>, instance_id: Uuid) -> bool {
    ctx.v1()
        .is_some_and(|context| context.can_see_emails(instance_id))
}

/// `plane.api.serializers.user.UserLiteSerializer` (model: `db.User`).
///
/// The class is manual since its `to_representation` pops `email` when
/// `_can_see_emails` is false (`plane/api/serializers/user.py:67-71`). Fields
/// are in DRF `_readable_fields` order.
#[derive(Clone, Debug)]
pub struct UserLiteSerializer<'a> {
    pub id: Uuid,
    pub first_name: &'a str,
    pub last_name: &'a str,
    pub email: Option<&'a str>,
    pub avatar: &'a str,
    pub avatar_url: Option<&'a str>,
    pub display_name: &'a str,
}

impl<'a> UserLiteSerializer<'a> {
    /// `_readable_fields` order.
    pub const FIELDS: &'static [&'static str] = &[
        "id",
        "first_name",
        "last_name",
        "email",
        "avatar",
        "avatar_url",
        "display_name",
    ];
    /// `fields=` semantics of the v1 base class.
    pub const MODE: FilterMode = FilterMode::RemoveFields;
}

impl<'a> DrfSerialize for UserLiteSerializer<'a> {
    fn drf_write(&self, w: &mut DrfWriter, ctx: &RenderCtx<'_>) -> Result<(), DrfError> {
        let mut obj = w.begin_object();
        if ctx.emits("id", Self::MODE) {
            obj.field_dyn("id", ctx, &DrfUuid(self.id))?;
        }
        if ctx.emits("first_name", Self::MODE) {
            obj.field_dyn("first_name", ctx, &self.first_name)?;
        }
        if ctx.emits("last_name", Self::MODE) {
            obj.field_dyn("last_name", ctx, &self.last_name)?;
        }
        // `to_representation` pops `email` after the base render when the
        // caller may not see it (`plane/api/serializers/user.py:67-71`).
        if ctx.emits("email", Self::MODE) && can_see_emails(ctx, self.id) {
            obj.field_dyn("email", ctx, &self.email)?;
        }
        if ctx.emits("avatar", Self::MODE) {
            obj.field_dyn("avatar", ctx, &self.avatar)?;
        }
        if ctx.emits("avatar_url", Self::MODE) {
            obj.field_dyn("avatar_url", ctx, &self.avatar_url)?;
        }
        if ctx.emits("display_name", Self::MODE) {
            obj.field_dyn("display_name", ctx, &self.display_name)?;
        }
        ctx.expansions()
            .write_injected(&mut obj, ctx, Self::FIELDS, Self::MODE)?;
        obj.end();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 14 names and their order, transcribed from
    /// `plane/api/serializers/base.py:98-113`.
    #[test]
    fn the_map_is_the_v1_dict() {
        let names: Vec<&str> = V1_EXPANSION_MAPPER.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            vec![
                "user",
                "workspace",
                "project",
                "default_assignee",
                "project_lead",
                "state",
                "created_by",
                "updated_by",
                "issue",
                "actor",
                "owned_by",
                "members",
                "parent",
                "estimate_point",
            ]
        );
        assert_eq!(
            expansion_serializer("estimate_point"),
            Some("plane.api.serializers.estimate.EstimatePointSerializer")
        );
        assert_eq!(
            expansion_serializer("parent"),
            Some("plane.api.serializers.issue.IssueLiteSerializer")
        );
        assert_eq!(
            expansion_serializer("workspace"),
            Some("plane.api.serializers.workspace.WorkspaceLiteSerializer")
        );
    }

    /// The app mapper's to-many names are absent from v1's, and v1 has
    /// `estimate_point` which the app's does not
    /// (`plane/api/serializers/base.py:98-113` vs
    /// `plane/app/serializers/base.py:30-84`). A handler that reuses the app's
    /// map would render `?expand=assignees` as an array where Django writes the
    /// bare `assignees_id` attribute (which does not exist: `null`).
    #[test]
    fn the_app_only_names_are_not_in_the_v1_map() {
        for name in [
            "assignees",
            "labels",
            "issue_cycle",
            "issue_relation",
            "issue_intake",
            "issue_reactions",
            "issue_link",
            "sub_issues",
            "issue_related",
        ] {
            assert!(
                !is_expansion_name(name),
                "{name} is an app-only expansion name"
            );
            assert!(crate::expand::is_expansion_name(name));
        }
        assert!(is_expansion_name("estimate_point"));
        assert!(!crate::expand::is_expansion_name("estimate_point"));
    }

    /// `getattr(instance, "<name>_id", None)`.
    #[test]
    fn the_id_fallback_is_a_pk_or_null() {
        let id = Uuid::parse_str("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb").expect("uuid");
        match id_fallback(Some(id)) {
            DrfValue::Uuid(value) => assert_eq!(value, id),
            other => panic!("expected a uuid, got {other:?}"),
        }
        assert!(matches!(id_fallback(None), DrfValue::Null));
    }

    const UTC: chrono_tz::Tz = chrono_tz::UTC;

    fn user(id: Uuid, email: Option<&str>) -> UserLiteSerializer<'_> {
        UserLiteSerializer {
            id,
            first_name: "Alice",
            last_name: "Anderson",
            email,
            avatar: "",
            avatar_url: None,
            display_name: "Alice A.",
        }
    }

    fn render_user(serializer: &UserLiteSerializer<'_>, ctx: &RenderCtx<'_>) -> String {
        String::from_utf8(crate::render(serializer, ctx).expect("render")).expect("utf-8")
    }

    /// `UserLiteSerializer.to_representation` pops `email` unless the caller
    /// may see it (`plane/api/serializers/user.py:48-71`): no request fails
    /// closed, the subject always sees their own address, and another user's
    /// address needs `include_email` or a non-guest workspace viewer.
    #[test]
    fn user_lite_hides_email_unless_allowed() {
        let alice = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
        let bob = Uuid::parse_str("22222222-2222-4222-8222-222222222222").expect("uuid");
        let serializer = user(alice, Some("alice@example.com"));
        let base = RenderCtx::new(&UTC, None, &[]);

        assert_eq!(
            render_user(&serializer, &base),
            r#"{"id":"11111111-1111-4111-8111-111111111111","first_name":"Alice","last_name":"Anderson","avatar":"","avatar_url":null,"display_name":"Alice A."}"#
        );

        let self_view = base.with_v1(V1Context::authenticated(alice, false));
        assert_eq!(
            render_user(&serializer, &self_view),
            r#"{"id":"11111111-1111-4111-8111-111111111111","first_name":"Alice","last_name":"Anderson","email":"alice@example.com","avatar":"","avatar_url":null,"display_name":"Alice A."}"#
        );

        let other_guest = base.with_v1(V1Context::authenticated(bob, false));
        assert!(!render_user(&serializer, &other_guest).contains("\"email\""));

        let other_member = base.with_v1(V1Context::authenticated(bob, true));
        assert!(
            render_user(&serializer, &other_member).contains("\"email\":\"alice@example.com\"")
        );

        let include = base.with_v1(V1Context {
            viewer_id: None,
            others_email_visible: false,
            include_email: true,
        });
        assert!(render_user(&serializer, &include).contains("\"email\":\"alice@example.com\""));

        // `fields=` removal still applies to the manual serializer.
        let entries = [crate::FieldEntry::name("first_name")];
        let masked = RenderCtx::new(&UTC, Some(&entries), &[])
            .with_v1(V1Context::authenticated(alice, false));
        assert_eq!(
            render_user(&serializer, &masked),
            r#"{"first_name":"Alice"}"#
        );
    }

    /// A nested serializer inherits the parent's v1 request context, which is
    /// how `context=self.context` propagates through `expand=` and nested
    /// fields (`plane/api/serializers/base.py:120-127`).
    #[test]
    fn nested_user_lite_inherits_the_v1_context() {
        let alice = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
        let bob = Uuid::parse_str("22222222-2222-4222-8222-222222222222").expect("uuid");
        let serializer = user(alice, Some("alice@example.com"));
        let value = DrfValue::nested(&serializer);
        let ctx = RenderCtx::new(&UTC, None, &[]).with_v1(V1Context::authenticated(bob, true));
        let mut writer = DrfWriter::new();
        value.write(&mut writer, &ctx).expect("write");
        let body = String::from_utf8(writer.into_vec()).expect("utf-8");
        assert!(body.contains("\"email\":\"alice@example.com\""), "{body}");

        let hidden = RenderCtx::new(&UTC, None, &[]).with_v1(V1Context::authenticated(bob, false));
        let mut writer = DrfWriter::new();
        value.write(&mut writer, &hidden).expect("write");
        let body = String::from_utf8(writer.into_vec()).expect("utf-8");
        assert!(!body.contains("\"email\""), "{body}");
    }

    /// A serializer field nested inside another serializer inherits the
    /// parent's v1 context through `ObjectWriter::field_nested` as well.
    #[test]
    fn a_nested_field_inherits_the_v1_context() {
        #[derive(Debug)]
        struct Parent<'a> {
            user: UserLiteSerializer<'a>,
        }
        impl DrfSerialize for Parent<'_> {
            fn drf_write(&self, w: &mut DrfWriter, ctx: &RenderCtx<'_>) -> Result<(), DrfError> {
                let mut obj = w.begin_object();
                obj.field_nested("user", ctx, Some(&self.user))?;
                obj.end();
                Ok(())
            }
        }
        let alice = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
        let bob = Uuid::parse_str("22222222-2222-4222-8222-222222222222").expect("uuid");
        let parent = Parent {
            user: user(alice, Some("alice@example.com")),
        };
        for (visible, expected) in [(true, true), (false, false)] {
            let ctx =
                RenderCtx::new(&UTC, None, &[]).with_v1(V1Context::authenticated(bob, visible));
            let body =
                String::from_utf8(crate::render(&parent, &ctx).expect("render")).expect("utf-8");
            assert_eq!(
                body.contains("\"email\":\"alice@example.com\""),
                expected,
                "{body}"
            );
        }
    }
}
