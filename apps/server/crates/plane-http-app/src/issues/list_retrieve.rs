// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! The three "one issue" read routes:
//!
//! * `GET /api/workspaces/{slug}/projects/{project_id}/issues/{pk}/` —
//!   `IssueViewSet.retrieve` (`plane/app/views/issue/base.py:477-624`);
//! * `GET /api/workspaces/{slug}/projects/{project_id}/issues/{pk}/archive/` —
//!   `IssueArchiveViewSet.retrieve` (`plane/app/views/issue/archive.py:222-255`);
//! * `GET /api/workspaces/{slug}/work-items/{project_identifier}-{issue_identifier}/`
//!   — `IssueDetailIdentifierEndpoint.get` (`plane/app/views/issue/base.py:1110-1368`).
//!
//! All three end in `IssueDetailSerializer`, whose 28 fields mix model columns
//! with annotations. The generated serializer skips an `Option` field that is
//! `None`, which is right for an *absent* annotation (`retrieve` has no
//! `is_intake`) but wrong for one that is present and `null`
//! (`attachment_count` with no rows, `cycle_id` with no cycle). This module
//! therefore renders the body through [`IssueDetail`], a transcription of the
//! generated `drf_write` that distinguishes the two.

use chrono::{DateTime, NaiveDate, Utc};
use deadpool_postgres::Client;
use http::Method;
use plane_core::error::APPLICATION_JSON;
use plane_db::plane_query;
use plane_drf::error::ViewError;
use plane_drf::registry::{Registry, RegistryError};
use plane_drf::view::{BoxFuture, ViewCtx, ViewResponse};
use plane_jobs::celery::args::TaskArg;
use plane_query::json::Json;
use plane_query::sql::{Sql, Value};
use plane_serializers::fields::{DrfPk, DrfUuid, DrfUuidList, PyDate};
use plane_serializers::{
    DrfError, DrfSerialize, DrfValue, DrfWriter, Expansion, Expansions, FilterMode, RenderCtx,
};
use uuid::Uuid;

use super::list_common::{
    client, error_body, kwarg_text, kwarg_uuid, project_with_membership, user_id,
};
use crate::common::jobs;
use crate::issues::sub_resources::sub_common::AssetParts;

/// Register the three routes.
pub fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry
        .viewset("plane.app.views.issue.base.IssueViewSet")?
        .action("retrieve", retrieve)?;
    registry
        .viewset("plane.app.views.issue.archive.IssueArchiveViewSet")?
        .action("retrieve", archive_retrieve)?;
    registry
        .api_view("plane.app.views.issue.base.IssueDetailIdentifierEndpoint")?
        .method(Method::GET, by_identifier)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The serializer
// ---------------------------------------------------------------------------

/// `IssueDetailSerializer`'s `_readable_fields` order.
const DETAIL_FIELDS: &[&str] = &[
    "id",
    "name",
    "state_id",
    "sort_order",
    "completed_at",
    "estimate_point",
    "priority",
    "start_date",
    "target_date",
    "sequence_id",
    "project_id",
    "parent_id",
    "cycle_id",
    "module_ids",
    "label_ids",
    "assignee_ids",
    "sub_issues_count",
    "created_at",
    "updated_at",
    "created_by",
    "updated_by",
    "attachment_count",
    "link_count",
    "is_draft",
    "archived_at",
    "description_html",
    "is_subscribed",
    "is_intake",
];

/// One issue's `IssueDetailSerializer` input.
///
/// `None` on an annotation field means "the attribute does not exist", which
/// DRF skips; `Some(None)` means "present and null", which DRF renders as
/// `null`.
#[derive(Debug, Clone)]
pub(crate) struct IssueDetail {
    id: Uuid,
    pub(crate) name: String,
    state_id: Option<Uuid>,
    sort_order: f64,
    completed_at: Option<DateTime<Utc>>,
    estimate_point: Option<Uuid>,
    pub(crate) priority: String,
    start_date: Option<NaiveDate>,
    target_date: Option<NaiveDate>,
    sequence_id: i64,
    project_id: Uuid,
    parent_id: Option<Uuid>,
    cycle_id: Option<Option<Uuid>>,
    module_ids: Option<Vec<Uuid>>,
    label_ids: Option<Vec<Uuid>>,
    assignee_ids: Option<Vec<Uuid>>,
    sub_issues_count: Option<Option<i64>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    created_by: Option<Uuid>,
    updated_by: Option<Uuid>,
    attachment_count: Option<Option<i64>>,
    link_count: Option<Option<i64>>,
    is_draft: bool,
    archived_at: Option<NaiveDate>,
    pub(crate) description_html: String,
    is_subscribed: Option<bool>,
    is_intake: Option<bool>,
}

impl DrfSerialize for IssueDetail {
    fn drf_write(&self, w: &mut DrfWriter, ctx: &RenderCtx<'_>) -> Result<(), DrfError> {
        let mut obj = w.begin_object();
        if ctx.emits("id", FilterMode::OutputOnly) {
            obj.field_dyn("id", ctx, &DrfUuid(self.id))?;
        }
        if ctx.emits("name", FilterMode::OutputOnly) {
            obj.field_dyn("name", ctx, &self.name.as_str())?;
        }
        if ctx.emits("state_id", FilterMode::OutputOnly) {
            obj.field_dyn("state_id", ctx, &self.state_id.map(DrfUuid))?;
        }
        if ctx.emits("sort_order", FilterMode::OutputOnly) {
            obj.field_dyn("sort_order", ctx, &self.sort_order)?;
        }
        if ctx.emits("completed_at", FilterMode::OutputOnly) {
            obj.field_dyn(
                "completed_at",
                ctx,
                &plane_serializers::fields::drf_datetime_opt(self.completed_at, ctx.tz()),
            )?;
        }
        if ctx.emits("estimate_point", FilterMode::OutputOnly) {
            obj.field_dyn("estimate_point", ctx, &self.estimate_point.map(DrfUuid))?;
        }
        if ctx.emits("priority", FilterMode::OutputOnly) {
            obj.field_dyn("priority", ctx, &self.priority.as_str())?;
        }
        if ctx.emits("start_date", FilterMode::OutputOnly) {
            obj.field_dyn("start_date", ctx, &self.start_date.map(PyDate))?;
        }
        if ctx.emits("target_date", FilterMode::OutputOnly) {
            obj.field_dyn("target_date", ctx, &self.target_date.map(PyDate))?;
        }
        if ctx.emits("sequence_id", FilterMode::OutputOnly) {
            obj.field_dyn("sequence_id", ctx, &self.sequence_id)?;
        }
        if ctx.emits("project_id", FilterMode::OutputOnly) {
            obj.field_dyn("project_id", ctx, &DrfUuid(self.project_id))?;
        }
        if ctx.emits("parent_id", FilterMode::OutputOnly) {
            obj.field_dyn("parent_id", ctx, &self.parent_id.map(DrfUuid))?;
        }
        if ctx.emits("cycle_id", FilterMode::OutputOnly)
            && let Some(cycle_id) = self.cycle_id
        {
            let value = match cycle_id {
                Some(cycle_id) => DrfPk::Uuid(cycle_id),
                None => DrfPk::Null,
            };
            obj.field_dyn("cycle_id", ctx, &value)?;
        }
        if ctx.emits("module_ids", FilterMode::OutputOnly)
            && let Some(ids) = &self.module_ids
        {
            obj.field_dyn("module_ids", ctx, &DrfUuidList(ids))?;
        }
        if ctx.emits("label_ids", FilterMode::OutputOnly)
            && let Some(ids) = &self.label_ids
        {
            obj.field_dyn("label_ids", ctx, &DrfUuidList(ids))?;
        }
        if ctx.emits("assignee_ids", FilterMode::OutputOnly)
            && let Some(ids) = &self.assignee_ids
        {
            obj.field_dyn("assignee_ids", ctx, &DrfUuidList(ids))?;
        }
        if ctx.emits("sub_issues_count", FilterMode::OutputOnly)
            && let Some(count) = self.sub_issues_count
        {
            obj.field_dyn("sub_issues_count", ctx, &count)?;
        }
        if ctx.emits("created_at", FilterMode::OutputOnly) {
            obj.field_dyn(
                "created_at",
                ctx,
                &plane_serializers::fields::drf_datetime(self.created_at, ctx.tz()),
            )?;
        }
        if ctx.emits("updated_at", FilterMode::OutputOnly) {
            obj.field_dyn(
                "updated_at",
                ctx,
                &plane_serializers::fields::drf_datetime(self.updated_at, ctx.tz()),
            )?;
        }
        if ctx.emits("created_by", FilterMode::OutputOnly) {
            obj.field_dyn("created_by", ctx, &self.created_by.map(DrfUuid))?;
        }
        if ctx.emits("updated_by", FilterMode::OutputOnly) {
            obj.field_dyn("updated_by", ctx, &self.updated_by.map(DrfUuid))?;
        }
        if ctx.emits("attachment_count", FilterMode::OutputOnly)
            && let Some(count) = self.attachment_count
        {
            obj.field_dyn("attachment_count", ctx, &count)?;
        }
        if ctx.emits("link_count", FilterMode::OutputOnly)
            && let Some(count) = self.link_count
        {
            obj.field_dyn("link_count", ctx, &count)?;
        }
        if ctx.emits("is_draft", FilterMode::OutputOnly) {
            obj.field_dyn("is_draft", ctx, &self.is_draft)?;
        }
        if ctx.emits("archived_at", FilterMode::OutputOnly) {
            obj.field_dyn("archived_at", ctx, &self.archived_at.map(PyDate))?;
        }
        if ctx.emits("description_html", FilterMode::OutputOnly) {
            obj.field_dyn("description_html", ctx, &self.description_html.as_str())?;
        }
        if ctx.emits("is_subscribed", FilterMode::OutputOnly)
            && let Some(value) = self.is_subscribed
        {
            obj.field_dyn("is_subscribed", ctx, &value)?;
        }
        if ctx.emits("is_intake", FilterMode::OutputOnly)
            && let Some(value) = self.is_intake
        {
            obj.field_dyn("is_intake", ctx, &value)?;
        }
        ctx.expansions()
            .write_injected(&mut obj, ctx, DETAIL_FIELDS, FilterMode::OutputOnly)?;
        obj.end();
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Reusable for the write path
// ---------------------------------------------------------------------------

// The write handlers that call these land in `plans/WORK_ITEMS.md` set A
// (`issues/write_issue.rs`); until they are registered the items are unused,
// which is expected rather than a stub — `to_json` is pinned against
// `drf_write` by the test at the bottom of this module.
#[allow(dead_code)]
impl IssueDetail {
    /// The serializer's `data` as an ordered JSON document: the same fields, in
    /// the same order, with `SkipField` semantics — a `None` on a *skippable*
    /// annotation writes no key, a `Some(None)` writes `null`.
    ///
    /// The field values are the DRF representations (ISO strings, canonical
    /// uuids), so rendering this document with
    /// [`Dialect::Drf`](plane_serde::Dialect::Drf) is byte-identical to
    /// [`DrfSerialize::drf_write`] — which the unit test at the bottom pins.
    /// Rendering it with [`Dialect::Django`](plane_serde::Dialect::Django) is
    /// `json.dumps(serializer.data, cls=DjangoJSONEncoder)`, the
    /// `current_instance` string a PATCH publishes.
    ///
    /// `expand` is not applied: the write paths never pass one
    /// (`IssueViewSet.partial_update` builds `IssueDetailSerializer(issue)` with
    /// no `expand=`), and the read handlers keep rendering through
    /// `drf_write`.
    pub(crate) fn to_json(&self, ctx: &RenderCtx<'_>) -> Json {
        let mut entries: Vec<(&str, Json)> = Vec::with_capacity(DETAIL_FIELDS.len());
        let mut push = |name: &'static str, value: Json| {
            if ctx.emits(name, FilterMode::OutputOnly) {
                entries.push((name, value));
            }
        };
        push("id", Json::uuid(self.id));
        push("name", Json::string(self.name.as_str()));
        push("state_id", Json::opt_uuid(self.state_id));
        push("sort_order", Json::Float(self.sort_order));
        push("completed_at", zoned_opt(self.completed_at, ctx));
        push("estimate_point", Json::opt_uuid(self.estimate_point));
        push("priority", Json::string(self.priority.as_str()));
        push("start_date", Json::opt_date(self.start_date));
        push("target_date", Json::opt_date(self.target_date));
        push("sequence_id", Json::Int(self.sequence_id));
        push("project_id", Json::uuid(self.project_id));
        push("parent_id", Json::opt_uuid(self.parent_id));
        if let Some(cycle_id) = self.cycle_id {
            push("cycle_id", Json::opt_uuid(cycle_id));
        }
        if let Some(ids) = &self.module_ids {
            push("module_ids", uuid_array(ids));
        }
        if let Some(ids) = &self.label_ids {
            push("label_ids", uuid_array(ids));
        }
        if let Some(ids) = &self.assignee_ids {
            push("assignee_ids", uuid_array(ids));
        }
        if let Some(count) = self.sub_issues_count {
            push("sub_issues_count", count.map_or(Json::Null, Json::Int));
        }
        push("created_at", zoned(self.created_at, ctx));
        push("updated_at", zoned(self.updated_at, ctx));
        push("created_by", Json::opt_uuid(self.created_by));
        push("updated_by", Json::opt_uuid(self.updated_by));
        if let Some(count) = self.attachment_count {
            push("attachment_count", count.map_or(Json::Null, Json::Int));
        }
        if let Some(count) = self.link_count {
            push("link_count", count.map_or(Json::Null, Json::Int));
        }
        push("is_draft", Json::Bool(self.is_draft));
        push("archived_at", Json::opt_date(self.archived_at));
        push(
            "description_html",
            Json::string(self.description_html.as_str()),
        );
        if let Some(value) = self.is_subscribed {
            push("is_subscribed", Json::Bool(value));
        }
        if let Some(value) = self.is_intake {
            push("is_intake", Json::Bool(value));
        }
        Json::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        )
    }

    /// `json.dumps(IssueDetailSerializer(issue).data, cls=DjangoJSONEncoder)` —
    /// the `current_instance` string `IssueViewSet.partial_update` publishes
    /// (`plane/app/views/issue/base.py:678,695,704,711`).
    ///
    /// The timezone matters: the datetime fields render in the *caller's*
    /// tz, exactly as `IssueDetailSerializer(issue)` would under
    /// `TimezoneMixin`. No `fields=`/`expand=` are passed, as at the call site.
    pub(crate) fn current_instance(&self, ctx: &ViewCtx<'_>) -> Result<String, ViewError> {
        self.dje_json(ctx.timezone.copied().unwrap_or(chrono_tz::UTC))
    }

    /// [`Self::current_instance`] with an explicit timezone (the call site's
    /// is `request.user.user_timezone`).
    pub(crate) fn dje_json(&self, timezone: chrono_tz::Tz) -> Result<String, ViewError> {
        let render_ctx = RenderCtx::new(&timezone, None, &[]);
        let json = self.to_json(&render_ctx);
        let bytes = plane_serde::to_vec(plane_serde::Dialect::Django, &json)
            .map_err(|error| ViewError::Unknown(error.to_string()))?;
        String::from_utf8(bytes).map_err(|error| ViewError::Unknown(error.to_string()))
    }
}

#[allow(dead_code)]
/// `DateTimeField.to_representation` in the active timezone
/// (`drf_datetime(value, ctx.tz())`).
fn zoned(value: DateTime<Utc>, ctx: &RenderCtx<'_>) -> Json {
    Json::DateTimeZoned(value.with_timezone(ctx.tz()).fixed_offset())
}

fn zoned_opt(value: Option<DateTime<Utc>>, ctx: &RenderCtx<'_>) -> Json {
    value.map_or(Json::Null, |value| zoned(value, ctx))
}

#[allow(dead_code)]
fn uuid_array(ids: &[Uuid]) -> Json {
    Json::Array(ids.iter().map(|id| Json::uuid(*id)).collect())
}

/// The `IssueViewSet.partial_update` pre-image
/// (`plane/app/views/issue/base.py:640-678`): the issue with the PATCH path's
/// own annotations, from which `current_instance` is rendered.
///
/// The queryset is `get_queryset()` (project + workspace + `issue_objects`)
/// with `apply_annotations`, plus the three `ArrayAgg` annotations with their
/// *filters* — which is why this is a separate statement from
/// [`retrieve`]'s: `assignee_ids` here joins `project_members` without
/// `deleted_at IS NULL`, and the arrays are aggregated over LEFT JOINs with a
/// `FILTER (WHERE …)` instead of correlated subqueries.
#[allow(dead_code)]
pub(crate) async fn patch_detail(
    client: &Client,
    slug: &str,
    project_id: Uuid,
    pk: Uuid,
) -> Result<Option<IssueDetail>, ViewError> {
    let sql = format!(
        "SELECT {ISSUE_COLUMNS}, {PATCH_ANNOTATIONS} \
         FROM issues \
         LEFT OUTER JOIN states ON issues.state_id = states.id \
         INNER JOIN projects ON issues.project_id = projects.id \
         INNER JOIN workspaces ON issues.workspace_id = workspaces.id \
         LEFT OUTER JOIN issue_labels ON issues.id = issue_labels.issue_id \
         LEFT OUTER JOIN issue_assignees ON issues.id = issue_assignees.issue_id \
         LEFT OUTER JOIN users ON issue_assignees.assignee_id = users.id \
         LEFT OUTER JOIN project_members ON users.id = project_members.member_id \
         LEFT OUTER JOIN module_issues ON issues.id = module_issues.issue_id \
         LEFT OUTER JOIN modules ON module_issues.module_id = modules.id \
         WHERE issues.deleted_at IS NULL \
           AND (states.group IS NULL OR states.group <> 'triage') \
           AND issues.archived_at IS NULL AND projects.archived_at IS NULL \
           AND NOT issues.is_draft \
           AND issues.project_id = $1 AND workspaces.slug = $2 AND issues.id = $3 \
         GROUP BY issues.id"
    );
    let query = Sql {
        text: sql,
        params: vec![
            Value::Uuid(project_id),
            Value::Text(slug.to_owned()),
            Value::Uuid(pk),
        ],
    };
    let Some(row) = fetch_one(client, &query).await? else {
        return Ok(None);
    };
    Ok(Some(patch_row(&row)?))
}

/// The PATCH pre-image's annotations, in [`detail_response`]'s column order.
///
/// `labels__id`/`assignees__id`/`issue_module__module_id` become
/// `ARRAY_AGG(DISTINCT …) FILTER (WHERE …)` over the joins the view adds
/// (`plane/app/views/issue/base.py:646-676`); the four subqueries are
/// `apply_annotations` (`:239-283`).
#[allow(dead_code)]
const PATCH_ANNOTATIONS: &str = "\
 (SELECT cycle_issues.cycle_id FROM cycle_issues \
   WHERE cycle_issues.issue_id = issues.id AND cycle_issues.deleted_at IS NULL \
   ORDER BY cycle_issues.created_at DESC LIMIT 1) AS cycle_id, \
 (SELECT COUNT(issue_links.id) FROM issue_links \
   WHERE issue_links.deleted_at IS NULL AND issue_links.issue_id = issues.id \
   GROUP BY issue_links.issue_id) AS link_count, \
 (SELECT COUNT(file_assets.id) FROM file_assets \
   WHERE file_assets.deleted_at IS NULL AND file_assets.entity_type = 'ISSUE_ATTACHMENT' \
     AND file_assets.issue_id = issues.id \
   GROUP BY file_assets.issue_id) AS attachment_count, \
 (SELECT COUNT(sub_issues.id) FROM issues sub_issues \
   LEFT OUTER JOIN states sub_states ON sub_issues.state_id = sub_states.id \
   INNER JOIN projects sub_projects ON sub_issues.project_id = sub_projects.id \
   WHERE sub_issues.deleted_at IS NULL \
     AND (sub_states.group IS NULL OR sub_states.group <> 'triage') \
     AND sub_issues.archived_at IS NULL AND sub_projects.archived_at IS NULL \
     AND NOT sub_issues.is_draft AND sub_issues.parent_id = issues.id \
   GROUP BY sub_issues.parent_id) AS sub_issues_count, \
 COALESCE(ARRAY_AGG(DISTINCT issue_labels.label_id) \
   FILTER (WHERE issue_labels.label_id IS NOT NULL AND issue_labels.deleted_at IS NULL), \
   ARRAY[]::uuid[]) AS label_ids, \
 COALESCE(ARRAY_AGG(DISTINCT issue_assignees.assignee_id) \
   FILTER (WHERE issue_assignees.assignee_id IS NOT NULL \
     AND project_members.is_active AND issue_assignees.deleted_at IS NULL), \
   ARRAY[]::uuid[]) AS assignee_ids, \
 COALESCE(ARRAY_AGG(DISTINCT module_issues.module_id) \
   FILTER (WHERE module_issues.module_id IS NOT NULL \
     AND modules.archived_at IS NULL AND module_issues.deleted_at IS NULL), \
   ARRAY[]::uuid[]) AS module_ids";

/// The intake-issue PATCH's issue pre-image
/// (`plane/app/views/intake/base.py:386-403`).
///
/// That queryset is `Issue.objects.annotate(label_ids=…, assignee_ids=…)`, so
/// only those two annotations exist and the other five (`cycle_id`,
/// `module_ids`, `sub_issues_count`, `attachment_count`, `link_count`) are
/// `SkipField`-dropped from `IssueDetailSerializer(issue).data`. The select
/// list is `ISSUE_COLUMNS` (28 columns, table order) followed by the two
/// arrays — the catalog's statement is
/// `intake/write_intake_issue_patch_queries.rs::INTAKE_ISSUE_PATCH_ISSUE`.
///
/// # Errors
///
/// A column type mismatch (impossible for the catalogued statement).
pub(crate) fn intake_pre_image(row: &tokio_postgres::Row) -> Result<IssueDetail, ViewError> {
    let name: String = row.get(12);
    let description_html: String = row.get(14);
    let priority: String = row.get(17);
    Ok(IssueDetail {
        id: row.get(5),
        name,
        state_id: row.get(9),
        sort_order: row.get(21),
        completed_at: row.get(22),
        estimate_point: row.get(11),
        priority,
        start_date: row.get(18),
        target_date: row.get(19),
        sequence_id: i64::from(row.get::<_, i32>(20)),
        project_id: row.get(6),
        parent_id: row.get(8),
        cycle_id: None,
        module_ids: None,
        label_ids: Some(row.get::<_, Option<Vec<Uuid>>>(28).unwrap_or_default()),
        assignee_ids: Some(row.get::<_, Option<Vec<Uuid>>>(29).unwrap_or_default()),
        sub_issues_count: None,
        created_at: row.get(0),
        updated_at: row.get(1),
        created_by: row.get(2),
        updated_by: row.get(3),
        attachment_count: None,
        link_count: None,
        is_draft: row.get(24),
        archived_at: row.get(23),
        description_html,
        is_subscribed: None,
        is_intake: None,
    })
}

/// Decode a [`patch_detail`] row; `is_subscribed`/`is_intake` are absent (the
/// PATCH queryset does not annotate them), so `SkipField` drops them.
#[allow(dead_code)]
fn patch_row(row: &tokio_postgres::Row) -> Result<IssueDetail, ViewError> {
    let name: String = row.get(12);
    let description_html: String = row.get(14);
    let priority: String = row.get(17);
    let cycle_id: Option<Uuid> = row.get(28);
    Ok(IssueDetail {
        id: row.get(5),
        name,
        state_id: row.get(9),
        sort_order: row.get(21),
        completed_at: row.get(22),
        estimate_point: row.get(11),
        priority,
        start_date: row.get(18),
        target_date: row.get(19),
        sequence_id: i64::from(row.get::<_, i32>(20)),
        project_id: row.get(6),
        parent_id: row.get(8),
        cycle_id: Some(cycle_id),
        module_ids: Some(row.get::<_, Option<Vec<Uuid>>>(34).unwrap_or_default()),
        label_ids: Some(row.get::<_, Option<Vec<Uuid>>>(32).unwrap_or_default()),
        assignee_ids: Some(row.get::<_, Option<Vec<Uuid>>>(33).unwrap_or_default()),
        sub_issues_count: Some(row.get(31)),
        created_at: row.get(0),
        updated_at: row.get(1),
        created_by: row.get(2),
        updated_by: row.get(3),
        attachment_count: Some(row.get(30)),
        link_count: Some(row.get(29)),
        is_draft: row.get(24),
        archived_at: row.get(23),
        description_html,
        is_subscribed: None,
        is_intake: None,
    })
}

// ---------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------

/// The issue columns of [`IssueDetail`], in table order.
const ISSUE_COLUMNS: &str = "issues.created_at, issues.updated_at, issues.created_by_id, \
     issues.updated_by_id, issues.deleted_at, issues.id, issues.project_id, \
     issues.workspace_id, issues.parent_id, issues.state_id, issues.point, \
     issues.estimate_point_id, issues.name, issues.description_json, \
     issues.description_html, issues.description_stripped, issues.description_binary, \
     issues.priority, issues.start_date, issues.target_date, issues.sequence_id, \
     issues.sort_order, issues.completed_at, issues.archived_at, issues.is_draft, \
     issues.external_source, issues.external_id, issues.type_id";

/// The four count/array annotations of `IssueViewSet.retrieve`
/// (`plane/app/views/issue/base.py:491-578`) and the identifier endpoint.
const DETAIL_ANNOTATIONS: &str = "\
 (SELECT cycle_issues.cycle_id FROM cycle_issues \
   WHERE cycle_issues.issue_id = issues.id \
   ORDER BY cycle_issues.created_at DESC LIMIT 1) AS cycle_id, \
 (SELECT COUNT(issue_links.id) FROM issue_links \
   WHERE issue_links.deleted_at IS NULL AND issue_links.issue_id = issues.id \
   GROUP BY issue_links.issue_id) AS link_count, \
 (SELECT COUNT(file_assets.id) FROM file_assets \
   WHERE file_assets.deleted_at IS NULL AND file_assets.entity_type = 'ISSUE_ATTACHMENT' \
     AND file_assets.issue_id = issues.id \
   GROUP BY file_assets.issue_id) AS attachment_count, \
 (SELECT COUNT(sub_issues.id) FROM issues sub_issues \
   LEFT OUTER JOIN states sub_states ON sub_issues.state_id = sub_states.id \
   INNER JOIN projects sub_projects ON sub_issues.project_id = sub_projects.id \
   WHERE sub_issues.deleted_at IS NULL \
     AND (sub_states.group IS NULL OR sub_states.group <> 'triage') \
     AND sub_issues.archived_at IS NULL AND sub_projects.archived_at IS NULL \
     AND NOT sub_issues.is_draft AND sub_issues.parent_id = issues.id \
   GROUP BY sub_issues.parent_id) AS sub_issues_count, \
 (SELECT ARRAY_AGG(DISTINCT issue_labels.label_id) FROM issue_labels \
   WHERE issue_labels.deleted_at IS NULL AND issue_labels.issue_id = issues.id \
   GROUP BY issue_labels.issue_id) AS label_ids, \
 (SELECT ARRAY_AGG(DISTINCT issue_assignees.assignee_id) FROM issue_assignees \
   INNER JOIN users ON issue_assignees.assignee_id = users.id \
   INNER JOIN project_members ON users.id = project_members.member_id \
   WHERE issue_assignees.deleted_at IS NULL AND project_members.is_active \
     AND project_members.deleted_at IS NULL AND issue_assignees.issue_id = issues.id \
   GROUP BY issue_assignees.issue_id) AS assignee_ids, \
 (SELECT ARRAY_AGG(DISTINCT module_issues.module_id) FROM module_issues \
   INNER JOIN modules ON module_issues.module_id = modules.id \
   WHERE module_issues.deleted_at IS NULL AND module_issues.issue_id = issues.id \
     AND modules.archived_at IS NULL \
   GROUP BY module_issues.issue_id) AS module_ids";

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `IssueViewSet.retrieve`.
fn retrieve<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let slug = kwarg_text(ctx, "slug")?;
        let project_id = kwarg_uuid(ctx, "project_id")?;
        let pk = kwarg_uuid(ctx, "pk")?;
        let user = user_id(ctx)?;
        let client = client(ctx)?;

        // `Project.objects.get(pk=project_id, workspace__slug=slug)`.
        let project = project_with_membership(client, slug, project_id, user).await?;

        let sql = format!(
            "SELECT {ISSUE_COLUMNS}, {DETAIL_ANNOTATIONS}, \
             EXISTS(SELECT 1 FROM issue_subscribers \
               INNER JOIN workspaces ON issue_subscribers.workspace_id = workspaces.id \
               WHERE workspaces.slug = $2 AND issue_subscribers.project_id = $1 \
                 AND issue_subscribers.issue_id = issues.id \
                 AND issue_subscribers.subscriber_id = $4 \
                 AND issue_subscribers.deleted_at IS NULL) AS is_subscribed \
             FROM issues \
             INNER JOIN workspaces ON issues.workspace_id = workspaces.id \
             WHERE issues.deleted_at IS NULL AND issues.project_id = $1 \
               AND workspaces.slug = $2 AND issues.id = $3"
        );
        let query = Sql {
            text: sql,
            params: vec![
                Value::Uuid(project_id),
                Value::Text(slug.to_owned()),
                Value::Uuid(pk),
                Value::Uuid(user),
            ],
        };
        let Some(row) = fetch_one(client, &query).await? else {
            return Ok(error_body(404, "The required object does not exist."));
        };

        if project.is_guest() && !project.guest_view_all_features {
            let created_by: Option<Uuid> = row.get(2);
            if created_by != Some(user) {
                return Ok(error_body(403, "You are not allowed to view this issue"));
            }
        }

        let expand = ctx.expand().unwrap_or_default();
        // `recent_visited_task.delay(slug, entity_name="issue",
        // entity_identifier=pk, user_id, project_id)` (`:617`).
        jobs::recent_visited_entity(
            ctx,
            "issue",
            TaskArg::uuid(pk),
            Some(TaskArg::uuid(project_id)),
            TaskArg::uuid(user),
        )
        .await?;

        detail_response(client, ctx, &row, false, &expand).await
    })
}

/// `IssueArchiveViewSet.retrieve`.
fn archive_retrieve<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let slug = kwarg_text(ctx, "slug")?;
        let project_id = kwarg_uuid(ctx, "project_id")?;
        let pk = kwarg_uuid(ctx, "pk")?;
        let user = user_id(ctx)?;
        let client = client(ctx)?;

        let sql = "SELECT issues.id, issues.name, issues.state_id, issues.sort_order, \
               issues.completed_at, issues.estimate_point_id, issues.priority, \
               issues.start_date, issues.target_date, issues.sequence_id, \
               issues.project_id, issues.parent_id, issues.created_at, \
               issues.updated_at, issues.created_by_id, issues.updated_by_id, \
               issues.is_draft, issues.archived_at, issues.description_html, \
               EXISTS(SELECT 1 FROM issue_subscribers \
                 INNER JOIN workspaces ON issue_subscribers.workspace_id = workspaces.id \
                 WHERE workspaces.slug = $2 AND issue_subscribers.project_id = $1 \
                   AND issue_subscribers.issue_id = issues.id \
                   AND issue_subscribers.subscriber_id = $4 \
                   AND issue_subscribers.deleted_at IS NULL) AS is_subscribed \
             FROM issues \
             INNER JOIN workspaces ON issues.workspace_id = workspaces.id \
             LEFT OUTER JOIN issue_types ON issues.type_id = issue_types.id \
             WHERE issues.deleted_at IS NULL \
               AND (issues.type_id IS NULL OR issue_types.is_epic = false) \
               AND issues.archived_at IS NOT NULL \
               AND issues.project_id = $1 AND workspaces.slug = $2 AND issues.id = $3";
        let query = Sql {
            text: sql.to_owned(),
            params: vec![
                Value::Uuid(project_id),
                Value::Text(slug.to_owned()),
                Value::Uuid(pk),
                Value::Uuid(user),
            ],
        };
        let Some(row) = fetch_one(client, &query).await? else {
            return Ok(error_body(404, "The required object does not exist."));
        };
        let expand = ctx.expand().unwrap_or_default();
        archived_response(client, ctx, &row, &expand).await
    })
}

/// `IssueDetailIdentifierEndpoint.get`.
fn by_identifier<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let slug = kwarg_text(ctx, "slug")?;
        let project_identifier = kwarg_text(ctx, "project_identifier")?;
        let issue_identifier = kwarg_text(ctx, "issue_identifier")?;

        // `strict_str_to_int`: digits with an optional leading `-`.
        let sequence_id = match strict_int(issue_identifier) {
            Some(value) => value,
            None => return Ok(error_body(400, "Invalid issue identifier")),
        };

        let user = user_id(ctx)?;
        let client = client(ctx)?;

        // Resolve the project through the caller's active membership so a
        // missing and a non-member project are indistinguishable (404)
        // (`plane/app/views/issue/base.py:1226-1233`).
        let statement = client
            .prepare_cached(IDENTIFIER_PROJECT.sql)
            .await
            .map_err(ViewError::from)?;
        let Some(row) = client
            .query_opt(&statement, &[&project_identifier, &slug, &user])
            .await
            .map_err(ViewError::from)?
        else {
            return Err(ViewError::ObjectDoesNotExist);
        };
        let project_id: Uuid = row.get(0);
        let guest_view_all_features: bool = row.get(1);

        let annotations = annotations_without_group_by();
        let sql = format!(
            "SELECT {ISSUE_COLUMNS}, {annotations}, \
             EXISTS(SELECT 1 FROM issue_subscribers \
               INNER JOIN workspaces ON issue_subscribers.workspace_id = workspaces.id \
               WHERE workspaces.slug = $2 AND issue_subscribers.project_id = $1 \
                 AND issue_subscribers.issue_id = issues.id \
                 AND issue_subscribers.subscriber_id = $4 \
                 AND issue_subscribers.deleted_at IS NULL) AS is_subscribed, \
             EXISTS(SELECT 1 FROM intake_issues \
               INNER JOIN workspaces ON intake_issues.workspace_id = workspaces.id \
               WHERE intake_issues.issue_id = issues.id \
                 AND intake_issues.status IN (-2, 0) \
                 AND workspaces.slug = $2 AND intake_issues.project_id = $1) AS is_intake \
             FROM issues \
             INNER JOIN workspaces ON issues.workspace_id = workspaces.id \
             WHERE issues.deleted_at IS NULL AND issues.project_id = $1 \
               AND workspaces.slug = $2 AND issues.sequence_id::bigint = $3"
        );
        let query = Sql {
            text: sql,
            params: vec![
                Value::Uuid(project_id),
                Value::Text(slug.to_owned()),
                Value::Int8(sequence_id),
                Value::Uuid(user),
            ],
        };
        let Some(row) = fetch_one(client, &query).await? else {
            return Ok(error_body(404, "The required object does not exist."));
        };

        let created_by: Option<Uuid> = row.get(2);
        if super::list_common::is_guest_member(client, slug, project_id, user).await?
            && !guest_view_all_features
            && created_by != Some(user)
        {
            return Ok(error_body(403, "You are not allowed to view this issue"));
        }

        let issue_id: Uuid = row.get(5);
        let expand = ctx.expand().unwrap_or_default();
        // `recent_visited_task.delay(slug, entity_name="issue",
        // entity_identifier=str(issue.id), user_id=str(user.id),
        // project_id=str(project.id))` (`:1359`).
        jobs::recent_visited_entity(
            ctx,
            "issue",
            TaskArg::str(issue_id.to_string()),
            Some(TaskArg::str(project_id.to_string())),
            TaskArg::str(user.to_string()),
        )
        .await?;

        detail_response(client, ctx, &row, true, &expand).await
    })
}

/// The same annotations without the `GROUP BY`, which makes an empty count
/// `0` rather than `null` — `IssueDetailIdentifierEndpoint` uses
/// `Func(F("id"), function="Count")` (`base.py:1150-1210`) while
/// `IssueViewSet.retrieve` groups by the outer reference.
fn annotations_without_group_by() -> String {
    DETAIL_ANNOTATIONS
        .replace(" GROUP BY issue_links.issue_id", "")
        .replace(" GROUP BY file_assets.issue_id", "")
        .replace(" GROUP BY sub_issues.parent_id", "")
}

plane_query! {
    /// `Project.objects.get(identifier__iexact=project_identifier,
    /// workspace__slug=slug, project_projectmember__member=request.user,
    /// project_projectmember__is_active=True)`
    /// (`plane/app/views/issue/base.py:1226-1231`).
    ///
    /// Bind order: `$1` identifier, `$2` workspace slug, `$3` user id.
    IDENTIFIER_PROJECT = "list_identifier_project",
    "SELECT projects.id, projects.guest_view_all_features \
     FROM projects \
     INNER JOIN workspaces ON projects.workspace_id = workspaces.id \
     INNER JOIN project_members pm ON projects.id = pm.project_id \
     WHERE UPPER(projects.identifier::text) = UPPER($1) AND workspaces.slug = $2 \
       AND projects.deleted_at IS NULL AND pm.member_id = $3 AND pm.is_active",
    [("id", Uuid), ("guest_view_all_features", Bool)]
}

// ---------------------------------------------------------------------------
// Row decoding
// ---------------------------------------------------------------------------

fn strict_int(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let (sign, digits) = match bytes[0] {
        b'-' => (-1i64, &value[1..]),
        _ => (1i64, value),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i64>().ok().map(|value| sign * value)
}

async fn fetch_one(client: &Client, sql: &Sql) -> Result<Option<tokio_postgres::Row>, ViewError> {
    Ok(sql.query(client).await?.into_iter().next())
}

#[derive(Default)]
struct DetailExpansionData {
    parent: Option<ParentExpansion>,
    reactions: Vec<ReactionExpansion>,
    links: Vec<LinkExpansion>,
    attachments: Vec<AttachmentExpansion>,
}

struct ParentExpansion {
    id: Uuid,
    sequence_id: i64,
    project_id: Uuid,
}

struct ReactionExpansion {
    id: Uuid,
    actor: Uuid,
    issue: Uuid,
    reaction: String,
    display_name: String,
}

struct LinkExpansion {
    id: Uuid,
    issue_id: Uuid,
    title: Option<String>,
    url: String,
    metadata: Option<String>,
    created_by_id: Option<Uuid>,
    created_at: DateTime<Utc>,
}

struct AttachmentExpansion {
    id: Uuid,
    asset: String,
    attributes: String,
    created_by: Option<Uuid>,
    updated_at: DateTime<Utc>,
    updated_by: Option<Uuid>,
    asset_url: Option<String>,
}

/// Resolve the `expand=` relations of `IssueDetailSerializer`
/// (`plane/app/serializers/base.py:142-190`): `parent`, `issue_reactions`,
/// `issue_link` and the special-cased `issue_attachments` block. The frontend
/// requests all four on every work-item detail load; leaving any unresolved
/// makes `Expansions::write_injected` fail with a 500.
async fn load_detail_expansions(
    client: &Client,
    issue_id: Uuid,
    parent_id: Option<Uuid>,
    expand: &[&str],
    _slug: &str,
) -> Result<DetailExpansionData, ViewError> {
    let mut data = DetailExpansionData::default();
    if expand.contains(&"parent")
        && let Some(parent_id) = parent_id
    {
        let rows = client
            .query(
                "SELECT id, sequence_id, project_id FROM issues WHERE id = $1",
                &[&parent_id],
            )
            .await
            .map_err(ViewError::from)?;
        if let Some(row) = rows.first() {
            data.parent = Some(ParentExpansion {
                id: row.get(0),
                sequence_id: i64::from(row.get::<_, i32>(1)),
                project_id: row.get(2),
            });
        }
    }
    if expand.contains(&"issue_reactions") {
        let rows = client
            .query(
                "SELECT r.id, r.actor_id, r.issue_id, r.reaction, COALESCE(u.display_name, '') \
                 FROM issue_reactions r LEFT JOIN users u ON u.id = r.actor_id \
                 WHERE r.deleted_at IS NULL AND r.issue_id = $1 \
                 ORDER BY r.created_at DESC",
                &[&issue_id],
            )
            .await
            .map_err(ViewError::from)?;
        data.reactions = rows
            .iter()
            .map(|row| ReactionExpansion {
                id: row.get(0),
                actor: row.get(1),
                issue: row.get(2),
                reaction: row.get(3),
                display_name: row.get(4),
            })
            .collect();
    }
    if expand.contains(&"issue_link") {
        let rows = client
            .query(
                "SELECT l.id, l.issue_id, l.title, l.url, l.metadata::text, l.created_by_id, l.created_at \
                 FROM issue_links l \
                 WHERE l.issue_id = $1 AND l.deleted_at IS NULL \
                 ORDER BY l.created_at DESC",
                &[&issue_id],
            )
            .await
            .map_err(ViewError::from)?;
        data.links = rows
            .iter()
            .map(|row| LinkExpansion {
                id: row.get(0),
                issue_id: row.get(1),
                title: row.get(2),
                url: row.get(3),
                metadata: row.get(4),
                created_by_id: row.get(5),
                created_at: row.get(6),
            })
            .collect();
    }
    if expand.contains(&"issue_attachments") {
        let rows = client
            .query(
                "SELECT f.id, f.asset, f.attributes::text, f.created_by_id, f.updated_at, \
                        f.updated_by_id, f.entity_type, f.project_id, f.issue_id, w.slug \
                 FROM file_assets f LEFT JOIN workspaces w ON w.id = f.workspace_id \
                 WHERE f.issue_id = $1 AND f.entity_type = 'ISSUE_ATTACHMENT' \
                   AND f.deleted_at IS NULL \
                 ORDER BY f.created_at DESC",
                &[&issue_id],
            )
            .await
            .map_err(ViewError::from)?;
        data.attachments = rows
            .iter()
            .map(|row| {
                let id: Uuid = row.get(0);
                let asset: String = row.get(1);
                let attributes: String = row.get(2);
                let created_by: Option<Uuid> = row.get(3);
                let updated_at: DateTime<Utc> = row.get(4);
                let updated_by: Option<Uuid> = row.get(5);
                let entity_type: Option<String> = row.get(6);
                let project_id: Option<Uuid> = row.get(7);
                let attachment_issue_id: Option<Uuid> = row.get(8);
                let workspace_slug: Option<String> = row.get(9);
                let asset_url = AssetParts {
                    id,
                    entity_type,
                    project_id,
                    issue_id: attachment_issue_id,
                    workspace_slug,
                }
                .url();
                AttachmentExpansion {
                    id,
                    asset,
                    attributes,
                    created_by,
                    updated_at,
                    updated_by,
                    asset_url,
                }
            })
            .collect();
    }
    Ok(data)
}

fn build_expansion_values(data: &DetailExpansionData) -> Vec<Expansion<'_>> {
    let mut values = Vec::new();

    let parent = match &data.parent {
        Some(parent) => DrfValue::Object(vec![
            ("id", DrfValue::Uuid(parent.id)),
            ("sequence_id", DrfValue::Int(parent.sequence_id)),
            ("project_id", DrfValue::Uuid(parent.project_id)),
        ]),
        None => DrfValue::Null,
    };
    values.push(Expansion {
        name: "parent",
        value: parent,
    });

    let reactions = data
        .reactions
        .iter()
        .map(|reaction| {
            DrfValue::Object(vec![
                ("id", DrfValue::Uuid(reaction.id)),
                ("actor", DrfValue::Uuid(reaction.actor)),
                ("issue", DrfValue::Uuid(reaction.issue)),
                ("reaction", DrfValue::Str(reaction.reaction.as_str())),
                (
                    "display_name",
                    DrfValue::Str(reaction.display_name.as_str()),
                ),
            ])
        })
        .collect();
    values.push(Expansion {
        name: "issue_reactions",
        value: DrfValue::Array(reactions),
    });

    let links = data
        .links
        .iter()
        .map(|link| {
            DrfValue::Object(vec![
                ("id", DrfValue::Uuid(link.id)),
                ("issue_id", DrfValue::Uuid(link.issue_id)),
                (
                    "title",
                    link.title.as_deref().map_or(DrfValue::Null, DrfValue::Str),
                ),
                ("url", DrfValue::Str(link.url.as_str())),
                (
                    "metadata",
                    link.metadata
                        .as_deref()
                        .map_or(DrfValue::Null, DrfValue::JsonText),
                ),
                (
                    "created_by_id",
                    link.created_by_id.map_or(DrfValue::Null, DrfValue::Uuid),
                ),
                ("created_at", DrfValue::DateTime(link.created_at)),
            ])
        })
        .collect();
    values.push(Expansion {
        name: "issue_link",
        value: DrfValue::Array(links),
    });

    let attachments = data
        .attachments
        .iter()
        .map(|attachment| {
            DrfValue::Object(vec![
                ("id", DrfValue::Uuid(attachment.id)),
                ("asset", DrfValue::Str(attachment.asset.as_str())),
                (
                    "attributes",
                    DrfValue::JsonText(attachment.attributes.as_str()),
                ),
                (
                    "created_by",
                    attachment.created_by.map_or(DrfValue::Null, DrfValue::Uuid),
                ),
                ("updated_at", DrfValue::DateTime(attachment.updated_at)),
                (
                    "updated_by",
                    attachment.updated_by.map_or(DrfValue::Null, DrfValue::Uuid),
                ),
                (
                    "asset_url",
                    attachment
                        .asset_url
                        .as_deref()
                        .map_or(DrfValue::Null, DrfValue::Str),
                ),
            ])
        })
        .collect();
    values.push(Expansion {
        name: "issue_attachments",
        value: DrfValue::Array(attachments),
    });

    values
}

fn detail_render_context<'a>(
    timezone: &'a chrono_tz::Tz,
    expand: &'a [&'a str],
    values: &'a [Expansion<'a>],
) -> RenderCtx<'a> {
    RenderCtx::new(timezone, None, expand).with_expansions(Expansions::new(expand, values))
}

/// `IssueViewSet.retrieve` / `IssueDetailIdentifierEndpoint` response.
async fn detail_response(
    client: &Client,
    ctx: &ViewCtx<'_>,
    row: &tokio_postgres::Row,
    is_intake: bool,
    expand: &[&str],
) -> Result<ViewResponse, ViewError> {
    let name: String = row.get(12);
    let description_html: String = row.get(14);
    let priority: String = row.get(17);
    let cycle_id: Option<Uuid> = row.get(28);
    let label_ids: Option<Vec<Uuid>> = row.get(32);
    let assignee_ids: Option<Vec<Uuid>> = row.get(33);
    let module_ids: Option<Vec<Uuid>> = row.get(34);
    let issue_id: Uuid = row.get(5);
    let parent_id: Option<Uuid> = row.get(8);
    let slug = kwarg_text(ctx, "slug")?;
    let timezone = ctx.timezone.copied().unwrap_or(chrono_tz::UTC);
    let expansion_data = load_detail_expansions(client, issue_id, parent_id, expand, slug).await?;
    let expansion_values = build_expansion_values(&expansion_data);
    let detail = IssueDetail {
        id: issue_id,
        name,
        state_id: row.get(9),
        sort_order: row.get(21),
        completed_at: row.get(22),
        estimate_point: row.get(11),
        priority,
        start_date: row.get(18),
        target_date: row.get(19),
        sequence_id: i64::from(row.get::<_, i32>(20)),
        project_id: row.get(6),
        parent_id,
        cycle_id: Some(cycle_id),
        module_ids: Some(module_ids.unwrap_or_default()),
        label_ids: Some(label_ids.unwrap_or_default()),
        assignee_ids: Some(assignee_ids.unwrap_or_default()),
        sub_issues_count: Some(row.get(31)),
        created_at: row.get(0),
        updated_at: row.get(1),
        created_by: row.get(2),
        updated_by: row.get(3),
        attachment_count: Some(row.get(30)),
        link_count: Some(row.get(29)),
        is_draft: row.get(24),
        archived_at: row.get(23),
        description_html,
        is_subscribed: Some(row.get(35)),
        is_intake: if is_intake { Some(row.get(36)) } else { None },
    };
    let context = detail_render_context(&timezone, expand, &expansion_values);
    Ok(ViewResponse::raw(
        200,
        APPLICATION_JSON,
        plane_serializers::render(&detail, &context)?,
    ))
}

/// `IssueArchiveViewSet.retrieve` response: every annotation is absent, so only
/// the model columns and `is_subscribed` are emitted.
async fn archived_response(
    client: &Client,
    ctx: &ViewCtx<'_>,
    row: &tokio_postgres::Row,
    expand: &[&str],
) -> Result<ViewResponse, ViewError> {
    let name: String = row.get(1);
    let description_html: String = row.get(18);
    let priority: String = row.get(6);
    let issue_id: Uuid = row.get(0);
    let parent_id: Option<Uuid> = row.get(11);
    let slug = kwarg_text(ctx, "slug")?;
    let timezone = ctx.timezone.copied().unwrap_or(chrono_tz::UTC);
    let expansion_data = load_detail_expansions(client, issue_id, parent_id, expand, slug).await?;
    let expansion_values = build_expansion_values(&expansion_data);
    let detail = IssueDetail {
        id: issue_id,
        name,
        state_id: row.get(2),
        sort_order: row.get(3),
        completed_at: row.get(4),
        estimate_point: row.get(5),
        priority,
        start_date: row.get(7),
        target_date: row.get(8),
        sequence_id: i64::from(row.get::<_, i32>(9)),
        project_id: row.get(10),
        parent_id,
        cycle_id: None,
        module_ids: None,
        label_ids: None,
        assignee_ids: None,
        sub_issues_count: None,
        created_at: row.get(12),
        updated_at: row.get(13),
        created_by: row.get(14),
        updated_by: row.get(15),
        attachment_count: None,
        link_count: None,
        is_draft: row.get(16),
        archived_at: row.get(17),
        description_html,
        is_subscribed: Some(row.get(19)),
        is_intake: None,
    };
    let context = detail_render_context(&timezone, expand, &expansion_values);
    Ok(ViewResponse::raw(
        200,
        APPLICATION_JSON,
        plane_serializers::render(&detail, &context)?,
    ))
}

#[cfg(test)]
mod write_path_tests {
    use super::*;
    use chrono::TimeZone;

    /// The fixture's `issue_alpha_completed` as `IssueViewSet.partial_update`
    /// materialises it, with the DJE string recorded from Django.
    fn sample() -> IssueDetail {
        IssueDetail {
            id: Uuid::parse_str("b5ca265c-52ee-4ee7-bfbd-c7b546fa4065").expect("uuid"),
            name: "Handle duplicate webhook delivery (ALPHA-003)".to_owned(),
            state_id: Some(Uuid::parse_str("940cca1a-bc0d-45c5-8f23-d2e3cc73ba30").expect("uuid")),
            sort_order: 65535.0,
            completed_at: Some(
                Utc.with_ymd_and_hms(2026, 4, 16, 2, 52, 12)
                    .single()
                    .expect("instant"),
            ),
            estimate_point: None,
            priority: "low".to_owned(),
            start_date: None,
            target_date: None,
            sequence_id: 4,
            project_id: Uuid::parse_str("b0063033-54f9-49d8-b5f3-6b7a1551c6a6").expect("uuid"),
            parent_id: None,
            cycle_id: Some(Some(
                Uuid::parse_str("9a27989a-e695-46c7-a9a9-0497f31e7d16").expect("uuid"),
            )),
            module_ids: Some(Vec::new()),
            label_ids: Some(vec![
                Uuid::parse_str("3e6f9c26-e729-4009-ab69-974b067075aa").expect("uuid"),
            ]),
            assignee_ids: Some(vec![
                Uuid::parse_str("2439a238-465d-452a-8136-f5e5840414cb").expect("uuid"),
                Uuid::parse_str("f1d4b6e4-0f7b-4fec-8130-208fa8cecc93").expect("uuid"),
            ]),
            sub_issues_count: Some(None),
            created_at: Utc
                .with_ymd_and_hms(2026, 10, 6, 23, 51, 0)
                .single()
                .expect("instant"),
            updated_at: Utc
                .with_ymd_and_hms(2026, 10, 7, 0, 6, 0)
                .single()
                .expect("instant"),
            created_by: Some(
                Uuid::parse_str("d44ae570-3de4-4413-af08-f686bf5b7235").expect("uuid"),
            ),
            updated_by: None,
            attachment_count: Some(None),
            link_count: Some(None),
            is_draft: false,
            archived_at: None,
            description_html: "<p>Handle duplicate webhook delivery (ALPHA-003) needs work.</p>"
                .to_owned(),
            is_subscribed: None,
            is_intake: None,
        }
    }

    /// `json.dumps(IssueDetailSerializer(issue).data, cls=DjangoJSONEncoder)`
    /// recorded from the fixture's `issue_alpha_completed` with the PATCH
    /// queryset (`plane/app/views/issue/base.py:640-678`).
    #[test]
    fn current_instance_is_django_json_dumps() {
        let expected = concat!(
            r#"{"id": "b5ca265c-52ee-4ee7-bfbd-c7b546fa4065", "#,
            r#""name": "Handle duplicate webhook delivery (ALPHA-003)", "#,
            r#""state_id": "940cca1a-bc0d-45c5-8f23-d2e3cc73ba30", "#,
            r#""sort_order": 65535.0, "#,
            r#""completed_at": "2026-04-16T02:52:12Z", "#,
            r#""estimate_point": null, "priority": "low", "start_date": null, "#,
            r#""target_date": null, "sequence_id": 4, "#,
            r#""project_id": "b0063033-54f9-49d8-b5f3-6b7a1551c6a6", "parent_id": null, "#,
            r#""cycle_id": "9a27989a-e695-46c7-a9a9-0497f31e7d16", "module_ids": [], "#,
            r#""label_ids": ["3e6f9c26-e729-4009-ab69-974b067075aa"], "#,
            r#""assignee_ids": ["2439a238-465d-452a-8136-f5e5840414cb", "f1d4b6e4-0f7b-4fec-8130-208fa8cecc93"], "#,
            r#""sub_issues_count": null, "#,
            r#""created_at": "2026-10-06T23:51:00Z", "updated_at": "2026-10-07T00:06:00Z", "#,
            r#""created_by": "d44ae570-3de4-4413-af08-f686bf5b7235", "updated_by": null, "#,
            r#""attachment_count": null, "link_count": null, "is_draft": false, "#,
            r#""archived_at": null, "#,
            r#""description_html": "<p>Handle duplicate webhook delivery (ALPHA-003) needs work.</p>"}"#,
        );
        assert_eq!(sample().dje_json(chrono_tz::UTC).expect("json"), expected);
    }

    /// The JSON builder is the serializer: rendering it with the DRF dialect is
    /// byte-identical to `drf_write`, for every shape and timezone.
    #[test]
    fn to_json_renders_like_the_serializer() {
        let mut variants = vec![sample()];
        let mut patch = sample();
        patch.cycle_id = Some(None);
        patch.module_ids = None;
        patch.label_ids = None;
        patch.assignee_ids = None;
        patch.sub_issues_count = None;
        patch.attachment_count = None;
        patch.link_count = None;
        variants.push(patch);
        let mut subscribed = sample();
        subscribed.is_subscribed = Some(true);
        subscribed.is_intake = Some(false);
        variants.push(subscribed);

        for timezone in [chrono_tz::UTC, chrono_tz::Asia::Kolkata] {
            let render_ctx = RenderCtx::new(&timezone, None, &[]);
            for detail in &variants {
                let from_serializer =
                    plane_serializers::render(detail, &render_ctx).expect("render");
                let from_json =
                    plane_serde::to_vec(plane_serde::Dialect::Drf, &detail.to_json(&render_ctx))
                        .expect("json");
                assert_eq!(
                    String::from_utf8(from_json).expect("utf8"),
                    String::from_utf8(from_serializer).expect("utf8"),
                    "timezone {timezone}"
                );
            }
        }
    }

    /// The PATCH annotations keep the retrieve column order, so `patch_row`
    /// can decode with the same indices.
    #[test]
    fn the_patch_annotations_keep_the_column_order() {
        let names: Vec<&str> = PATCH_ANNOTATIONS
            .split(") AS ")
            .skip(1)
            .map(|rest| rest.split([',', '\n']).next().unwrap_or("").trim())
            .collect();
        assert_eq!(
            names,
            vec![
                "cycle_id",
                "link_count",
                "attachment_count",
                "sub_issues_count",
                "label_ids",
                "assignee_ids",
                "module_ids",
            ]
        );
    }
}
