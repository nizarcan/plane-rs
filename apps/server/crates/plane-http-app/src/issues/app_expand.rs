// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! App-surface (`DynamicBaseSerializer`) `expand=` resolution for
//! `IssueDetailSerializer` / `IssueSerializer`.
//!
//! `plane/app/serializers/base.py:30-84,104-190` injects every mapper name
//! into `self.fields` and then replaces it during `to_representation`:
//!
//! * a mapper name resolves against `getattr(instance, name)`: a manager
//!   renders a nested list, a model renders a nested object, `None` stays
//!   `null`, and a missing attribute is an `AttributeError` (500) emitted as
//!   an unresolved expansion by `Expansions::write_injected`;
//! * a non-mapper name that is a serializer field becomes
//!   `getattr(instance, "<name>_id", None)`;
//! * `issue_attachments` is appended last, after every mapper name.
//!
//! The nested serializer classes, field order and source expressions are the
//! generated `plane_serializers::generated::app_*` tables. This module loads
//! the relations for a batch of issues and builds `DrfValue` trees in those
//! exact shapes.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use deadpool_postgres::Client;
use plane_db::models::issue::Issue;
use plane_drf::error::ViewError;
use plane_serializers::{DrfValue, Expansion};
use uuid::Uuid;

use crate::issues::sub_resources::sub_common::AssetParts;
use crate::projects::lite;

/// One issue's columns that `expand=` can resolve against.
#[derive(Clone, Debug)]
pub(crate) struct IssueKey {
    pub id: Uuid,
    pub workspace_id: Option<Uuid>,
    pub project_id: Uuid,
    pub state_id: Option<Uuid>,
    pub parent_id: Option<Uuid>,
    pub created_by_id: Option<Uuid>,
    pub updated_by_id: Option<Uuid>,
    pub estimate_point_id: Option<Uuid>,
}

#[derive(Debug)]
struct StateData {
    id: Uuid,
    name: String,
    color: String,
    group: String,
}

#[derive(Debug)]
struct ParentData {
    id: Uuid,
    sequence_id: i64,
    project_id: Uuid,
}

#[derive(Debug)]
struct LabelData {
    id: Uuid,
    name: String,
    color: String,
    parent_id: Option<Uuid>,
    project_id: Option<Uuid>,
    workspace_id: Uuid,
    sort_order: f64,
}

#[derive(Debug)]
struct ReactionData {
    id: Uuid,
    actor: Uuid,
    issue: Uuid,
    reaction: String,
    display_name: String,
}

#[derive(Debug)]
struct LinkData {
    id: Uuid,
    issue_id: Uuid,
    title: Option<String>,
    url: String,
    metadata: Option<String>,
    created_by_id: Option<Uuid>,
    created_at: DateTime<Utc>,
}

#[derive(Debug)]
struct AttachmentData {
    id: Uuid,
    asset: String,
    attributes: String,
    created_by: Option<Uuid>,
    updated_at: DateTime<Utc>,
    updated_by: Option<Uuid>,
    asset_url: Option<String>,
}

#[derive(Debug, Clone)]
struct CycleData {
    id: Uuid,
    issue_id: Uuid,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    created_by: Option<Uuid>,
    updated_by: Option<Uuid>,
    project: Uuid,
    workspace: Uuid,
    cycle: Uuid,
}

#[derive(Debug, Clone)]
struct RelationData {
    id: Uuid,
    project_id: Uuid,
    sequence_id: i64,
    relation_type: String,
    name: String,
    state_id: Option<Uuid>,
    priority: String,
    created_by: Option<Uuid>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    updated_by: Option<Uuid>,
}

#[derive(Debug)]
struct IntakeData {
    id: Uuid,
    status: i64,
    duplicate_to: Option<Uuid>,
    snoozed_till: Option<DateTime<Utc>>,
    source: Option<String>,
}

#[derive(Default)]
pub(crate) struct AppExpansionData {
    workspaces: HashMap<Uuid, lite::LiteWorkspace>,
    projects: HashMap<Uuid, lite::LiteProject>,
    users: HashMap<Uuid, lite::LiteUser>,
    states: HashMap<Uuid, StateData>,
    parents: HashMap<Uuid, ParentData>,
    assignees: HashMap<Uuid, Vec<Uuid>>,
    labels: HashMap<Uuid, Vec<LabelData>>,
    reactions: HashMap<Uuid, Vec<ReactionData>>,
    links: HashMap<Uuid, Vec<LinkData>>,
    attachments: HashMap<Uuid, Vec<AttachmentData>>,
    cycles: HashMap<Uuid, Vec<CycleData>>,
    relations: HashMap<Uuid, Vec<RelationData>>,
    related: HashMap<Uuid, Vec<RelationData>>,
    intakes: HashMap<Uuid, Vec<IntakeData>>,
    full_issues: HashMap<Uuid, Issue>,
}

fn wants(requested: &[&str], name: &str) -> bool {
    requested.contains(&name)
}

fn push_map<T>(map: &mut HashMap<Uuid, Vec<T>>, key: Uuid, value: T) {
    map.entry(key).or_default().push(value);
}

/// Load every relation the requested mapper names need for a batch of issues.
pub(crate) async fn load(
    client: &Client,
    keys: &[IssueKey],
    requested: &[&str],
    viewer: Uuid,
) -> Result<AppExpansionData, ViewError> {
    let mut data = AppExpansionData::default();
    if keys.is_empty() || requested.is_empty() {
        return Ok(data);
    }
    let ids: Vec<Uuid> = unique(keys.iter().map(|key| key.id));

    let mut workspace_ids = HashSet::new();
    let mut project_ids = HashSet::new();
    let mut state_ids = HashSet::new();
    let mut user_ids = HashSet::new();
    let mut parent_ids = HashSet::new();
    let mut label_issue_ids = HashSet::new();
    let mut assignee_issue_ids = HashSet::new();

    if wants(requested, "workspace") {
        workspace_ids.extend(keys.iter().filter_map(|key| key.workspace_id));
    }
    if wants(requested, "project") {
        project_ids.extend(keys.iter().map(|key| key.project_id));
    }
    if wants(requested, "state") {
        state_ids.extend(keys.iter().filter_map(|key| key.state_id));
    }
    if wants(requested, "created_by") {
        user_ids.extend(keys.iter().filter_map(|key| key.created_by_id));
    }
    if wants(requested, "updated_by") {
        user_ids.extend(keys.iter().filter_map(|key| key.updated_by_id));
    }
    if wants(requested, "parent") {
        parent_ids.extend(keys.iter().filter_map(|key| key.parent_id));
    }
    if wants(requested, "labels") {
        label_issue_ids.extend(keys.iter().map(|key| key.id));
    }
    if wants(requested, "assignees") {
        assignee_issue_ids.extend(keys.iter().map(|key| key.id));
    }

    if wants(requested, "issue_cycle") {
        let sql = format!(
            "SELECT {} FROM issues WHERE issues.id = ANY($1)",
            Issue::COLUMNS.replace("{alias}", "issues")
        );
        let rows = client
            .query(sql.as_str(), &[&ids])
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue = Issue::from_row(row, 0).map_err(ViewError::from)?;
            if let Some(state_id) = issue.state_id {
                state_ids.insert(state_id);
            }
            project_ids.insert(issue.project_id);
            label_issue_ids.insert(issue.id);
            assignee_issue_ids.insert(issue.id);
            data.full_issues.insert(issue.id, issue);
        }
    }

    if !assignee_issue_ids.is_empty() {
        let issue_ids: Vec<Uuid> = assignee_issue_ids.into_iter().collect();
        let rows = client
            .query(
                "SELECT issue_assignees.issue_id, users.id \
                 FROM issue_assignees \
                 INNER JOIN users ON users.id = issue_assignees.assignee_id \
                 WHERE issue_assignees.deleted_at IS NULL \
                   AND issue_assignees.issue_id = ANY($1) \
                 ORDER BY issue_assignees.issue_id, users.created_at DESC",
                &[&issue_ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue_id: Uuid = row.try_get(0).map_err(ViewError::from)?;
            let user_id: Uuid = row.try_get(1).map_err(ViewError::from)?;
            push_map(&mut data.assignees, issue_id, user_id);
            user_ids.insert(user_id);
        }
    }

    if !label_issue_ids.is_empty() {
        let issue_ids: Vec<Uuid> = label_issue_ids.into_iter().collect();
        let rows = client
            .query(
                "SELECT issue_labels.issue_id, labels.id, labels.name, labels.color, \
                        labels.parent_id, labels.project_id, labels.workspace_id, \
                        labels.sort_order \
                 FROM issue_labels \
                 INNER JOIN labels ON labels.id = issue_labels.label_id \
                 WHERE issue_labels.deleted_at IS NULL AND labels.deleted_at IS NULL \
                   AND issue_labels.issue_id = ANY($1) \
                 ORDER BY issue_labels.issue_id, labels.created_at DESC",
                &[&issue_ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue_id: Uuid = row.try_get(0).map_err(ViewError::from)?;
            push_map(
                &mut data.labels,
                issue_id,
                LabelData {
                    id: row.try_get(1).map_err(ViewError::from)?,
                    name: row.try_get(2).map_err(ViewError::from)?,
                    color: row.try_get(3).map_err(ViewError::from)?,
                    parent_id: row.try_get(4).map_err(ViewError::from)?,
                    project_id: row.try_get(5).map_err(ViewError::from)?,
                    workspace_id: row.try_get(6).map_err(ViewError::from)?,
                    sort_order: row.try_get(7).map_err(ViewError::from)?,
                },
            );
        }
    }

    if !project_ids.is_empty() {
        data.projects = lite::load_projects(client, &project_ids).await?;
    }
    if !workspace_ids.is_empty() {
        data.workspaces = lite::load_workspaces(client, &workspace_ids).await?;
    }
    if !user_ids.is_empty() {
        data.users = lite::load_users(client, &user_ids).await?;
    }
    if !state_ids.is_empty() {
        let ids: Vec<Uuid> = state_ids.into_iter().collect();
        let rows = client
            .query(
                "SELECT states.id, states.name, states.color, states.\"group\" \
                 FROM states WHERE states.id = ANY($1) AND states.deleted_at IS NULL",
                &[&ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let id: Uuid = row.try_get(0).map_err(ViewError::from)?;
            data.states.insert(
                id,
                StateData {
                    id,
                    name: row.try_get(1).map_err(ViewError::from)?,
                    color: row.try_get(2).map_err(ViewError::from)?,
                    group: row.try_get(3).map_err(ViewError::from)?,
                },
            );
        }
    }
    if !parent_ids.is_empty() {
        let ids: Vec<Uuid> = parent_ids.into_iter().collect();
        let rows = client
            .query(
                "SELECT issues.id, issues.sequence_id, issues.project_id \
                 FROM issues WHERE issues.id = ANY($1)",
                &[&ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let id: Uuid = row.try_get(0).map_err(ViewError::from)?;
            data.parents.insert(
                id,
                ParentData {
                    id,
                    sequence_id: i64::from(row.try_get::<_, i32>(1).map_err(ViewError::from)?),
                    project_id: row.try_get(2).map_err(ViewError::from)?,
                },
            );
        }
    }

    let asset_ids = lite::asset_ids(&data.projects, &data.workspaces, &data.users);
    if !asset_ids.is_empty() {
        let urls = lite::load_asset_urls(client, &asset_ids).await?;
        lite::apply_projects(&mut data.projects, &urls)?;
        lite::apply_workspaces(&mut data.workspaces, &urls)?;
        lite::apply_users(&mut data.users, &urls)?;
    }

    if wants(requested, "issue_reactions") {
        let rows = client
            .query(
                "SELECT issue_reactions.id, issue_reactions.actor_id, \
                        issue_reactions.issue_id, issue_reactions.reaction, \
                        COALESCE(users.display_name, '') \
                 FROM issue_reactions \
                 LEFT JOIN users ON users.id = issue_reactions.actor_id \
                 WHERE issue_reactions.deleted_at IS NULL \
                   AND issue_reactions.issue_id = ANY($1) \
                 ORDER BY issue_reactions.issue_id, issue_reactions.created_at DESC",
                &[&ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue_id: Uuid = row.try_get(2).map_err(ViewError::from)?;
            push_map(
                &mut data.reactions,
                issue_id,
                ReactionData {
                    id: row.try_get(0).map_err(ViewError::from)?,
                    actor: row.try_get(1).map_err(ViewError::from)?,
                    issue: issue_id,
                    reaction: row.try_get(3).map_err(ViewError::from)?,
                    display_name: row.try_get(4).map_err(ViewError::from)?,
                },
            );
        }
    }

    if wants(requested, "issue_link") {
        let rows = client
            .query(
                "SELECT issue_links.id, issue_links.issue_id, issue_links.title, \
                        issue_links.url, issue_links.metadata::text, \
                        issue_links.created_by_id, issue_links.created_at \
                 FROM issue_links \
                 WHERE issue_links.deleted_at IS NULL AND issue_links.issue_id = ANY($1) \
                 ORDER BY issue_links.issue_id, issue_links.created_at DESC",
                &[&ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue_id: Uuid = row.try_get(1).map_err(ViewError::from)?;
            push_map(
                &mut data.links,
                issue_id,
                LinkData {
                    id: row.try_get(0).map_err(ViewError::from)?,
                    issue_id,
                    title: row.try_get(2).map_err(ViewError::from)?,
                    url: row.try_get(3).map_err(ViewError::from)?,
                    metadata: row.try_get(4).map_err(ViewError::from)?,
                    created_by_id: row.try_get(5).map_err(ViewError::from)?,
                    created_at: row.try_get(6).map_err(ViewError::from)?,
                },
            );
        }
    }

    if wants(requested, "issue_attachments") {
        let rows = client
            .query(
                "SELECT file_assets.id, file_assets.issue_id, file_assets.asset, \
                        file_assets.attributes::text, file_assets.created_by_id, \
                        file_assets.updated_at, file_assets.updated_by_id, \
                        file_assets.entity_type, file_assets.project_id, workspaces.slug \
                 FROM file_assets \
                 LEFT JOIN workspaces ON workspaces.id = file_assets.workspace_id \
                 WHERE file_assets.issue_id = ANY($1) \
                   AND file_assets.entity_type = 'ISSUE_ATTACHMENT' \
                   AND file_assets.deleted_at IS NULL \
                 ORDER BY file_assets.issue_id, file_assets.created_at DESC",
                &[&ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let id: Uuid = row.try_get(0).map_err(ViewError::from)?;
            let issue_id: Uuid = row.try_get(1).map_err(ViewError::from)?;
            let asset: String = row.try_get(2).map_err(ViewError::from)?;
            let attributes: String = row.try_get(3).map_err(ViewError::from)?;
            let created_by: Option<Uuid> = row.try_get(4).map_err(ViewError::from)?;
            let updated_at: DateTime<Utc> = row.try_get(5).map_err(ViewError::from)?;
            let updated_by: Option<Uuid> = row.try_get(6).map_err(ViewError::from)?;
            let entity_type: Option<String> = row.try_get(7).map_err(ViewError::from)?;
            let project_id: Option<Uuid> = row.try_get(8).map_err(ViewError::from)?;
            let workspace_slug: Option<String> = row.try_get(9).map_err(ViewError::from)?;
            let asset_url = AssetParts {
                id,
                entity_type,
                project_id,
                issue_id: Some(issue_id),
                workspace_slug,
            }
            .url();
            push_map(
                &mut data.attachments,
                issue_id,
                AttachmentData {
                    id,
                    asset,
                    attributes,
                    created_by,
                    updated_at,
                    updated_by,
                    asset_url,
                },
            );
        }
    }

    if wants(requested, "issue_cycle") {
        let rows = client
            .query(
                "SELECT cycle_issues.id, cycle_issues.issue_id, cycle_issues.created_at, \
                        cycle_issues.updated_at, cycle_issues.deleted_at, \
                        cycle_issues.created_by_id, cycle_issues.updated_by_id, \
                        cycle_issues.project_id, cycle_issues.workspace_id, \
                        cycle_issues.cycle_id \
                 FROM cycle_issues \
                 WHERE cycle_issues.deleted_at IS NULL AND cycle_issues.issue_id = ANY($1) \
                 ORDER BY cycle_issues.issue_id, cycle_issues.created_at DESC",
                &[&ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue_id: Uuid = row.try_get(1).map_err(ViewError::from)?;
            push_map(
                &mut data.cycles,
                issue_id,
                CycleData {
                    id: row.try_get(0).map_err(ViewError::from)?,
                    issue_id,
                    created_at: row.try_get(2).map_err(ViewError::from)?,
                    updated_at: row.try_get(3).map_err(ViewError::from)?,
                    deleted_at: row.try_get(4).map_err(ViewError::from)?,
                    created_by: row.try_get(5).map_err(ViewError::from)?,
                    updated_by: row.try_get(6).map_err(ViewError::from)?,
                    project: row.try_get(7).map_err(ViewError::from)?,
                    workspace: row.try_get(8).map_err(ViewError::from)?,
                    cycle: row.try_get(9).map_err(ViewError::from)?,
                },
            );
        }
    }

    let wants_relation = wants(requested, "issue_relation");
    let wants_related = wants(requested, "issue_related");
    if wants_relation || wants_related {
        let visible_related = plane_permissions::visible_issue_sql("related", "$2");
        let visible_own = plane_permissions::visible_issue_sql("own", "$2");
        let sql = format!(
            "SELECT r.issue_id, r.related_issue_id, r.relation_type, \
                    r.created_by_id, r.created_at, r.updated_at, r.updated_by_id, \
                    related.project_id, related.sequence_id, related.name, \
                    related.state_id, related.priority, \
                    own.project_id, own.sequence_id, own.name, \
                    own.state_id, own.priority \
             FROM issue_relations r \
             INNER JOIN issues related ON related.id = r.related_issue_id \
             INNER JOIN issues own ON own.id = r.issue_id \
             WHERE r.deleted_at IS NULL AND ( \
               (r.issue_id = ANY($1) AND $3::bool AND {visible_related}) \
               OR (r.related_issue_id = ANY($1) AND $4::bool AND {visible_own}) \
             ) \
             ORDER BY r.created_at DESC"
        );
        let rows = client
            .query(
                sql.as_str(),
                &[&ids, &viewer, &wants_relation, &wants_related],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue_id: Uuid = row.try_get(0).map_err(ViewError::from)?;
            let related_issue_id: Uuid = row.try_get(1).map_err(ViewError::from)?;
            let relation_type: String = row.try_get(2).map_err(ViewError::from)?;
            let created_by: Option<Uuid> = row.try_get(3).map_err(ViewError::from)?;
            let created_at: DateTime<Utc> = row.try_get(4).map_err(ViewError::from)?;
            let updated_at: DateTime<Utc> = row.try_get(5).map_err(ViewError::from)?;
            let updated_by: Option<Uuid> = row.try_get(6).map_err(ViewError::from)?;
            if wants_relation {
                push_map(
                    &mut data.relations,
                    issue_id,
                    RelationData {
                        id: related_issue_id,
                        project_id: row.try_get(7).map_err(ViewError::from)?,
                        sequence_id: i64::from(row.try_get::<_, i32>(8).map_err(ViewError::from)?),
                        relation_type: relation_type.clone(),
                        name: row.try_get(9).map_err(ViewError::from)?,
                        state_id: row.try_get(10).map_err(ViewError::from)?,
                        priority: row.try_get(11).map_err(ViewError::from)?,
                        created_by,
                        created_at,
                        updated_at,
                        updated_by,
                    },
                );
            }
            if wants_related {
                push_map(
                    &mut data.related,
                    related_issue_id,
                    RelationData {
                        id: issue_id,
                        project_id: row.try_get(12).map_err(ViewError::from)?,
                        sequence_id: i64::from(row.try_get::<_, i32>(13).map_err(ViewError::from)?),
                        relation_type,
                        name: row.try_get(14).map_err(ViewError::from)?,
                        state_id: row.try_get(15).map_err(ViewError::from)?,
                        priority: row.try_get(16).map_err(ViewError::from)?,
                        created_by,
                        created_at,
                        updated_at,
                        updated_by,
                    },
                );
            }
        }
    }

    if wants(requested, "issue_intake") {
        let rows = client
            .query(
                "SELECT intake_issues.issue_id, intake_issues.id, intake_issues.status, \
                        intake_issues.duplicate_to_id, intake_issues.snoozed_till, \
                        intake_issues.source \
                 FROM intake_issues \
                 WHERE intake_issues.deleted_at IS NULL \
                   AND intake_issues.issue_id = ANY($1) \
                 ORDER BY intake_issues.issue_id, intake_issues.created_at DESC",
                &[&ids],
            )
            .await
            .map_err(ViewError::from)?;
        for row in &rows {
            let issue_id: Uuid = row.try_get(0).map_err(ViewError::from)?;
            push_map(
                &mut data.intakes,
                issue_id,
                IntakeData {
                    id: row.try_get(1).map_err(ViewError::from)?,
                    status: i64::from(row.try_get::<_, i32>(2).map_err(ViewError::from)?),
                    duplicate_to: row.try_get(3).map_err(ViewError::from)?,
                    snoozed_till: row.try_get(4).map_err(ViewError::from)?,
                    source: row.try_get(5).map_err(ViewError::from)?,
                },
            );
        }
    }

    Ok(data)
}

fn unique(values: impl Iterator<Item = Uuid>) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = values.collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn opt_str(value: Option<&str>) -> DrfValue<'_> {
    value.map_or(DrfValue::Null, DrfValue::Str)
}

fn opt_uuid(value: Option<Uuid>) -> DrfValue<'static> {
    value.map_or(DrfValue::Null, DrfValue::Uuid)
}

fn opt_date(value: Option<chrono::NaiveDate>) -> DrfValue<'static> {
    value.map_or(DrfValue::Null, |date| {
        DrfValue::String(date.format("%Y-%m-%d").to_string())
    })
}

fn opt_datetime(value: Option<DateTime<Utc>>) -> DrfValue<'static> {
    value.map_or(DrfValue::Null, DrfValue::DateTime)
}

fn user_value(user: &lite::LiteUser) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(user.id)),
        ("first_name", DrfValue::Str(&user.first_name)),
        ("last_name", DrfValue::Str(&user.last_name)),
        ("avatar", DrfValue::Str(&user.avatar)),
        ("avatar_url", opt_str(user.avatar_url.as_deref())),
        ("is_bot", DrfValue::Bool(user.is_bot)),
        ("display_name", DrfValue::Str(&user.display_name)),
    ])
}

fn workspace_value(workspace: &lite::LiteWorkspace) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("name", DrfValue::Str(&workspace.name)),
        ("slug", DrfValue::Str(&workspace.slug)),
        ("id", DrfValue::Uuid(workspace.id)),
        ("logo_url", opt_str(workspace.logo_url.as_deref())),
    ])
}

fn project_value(project: &lite::LiteProject) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(project.id)),
        ("identifier", DrfValue::Str(&project.identifier)),
        ("name", DrfValue::Str(&project.name)),
        ("cover_image", opt_str(project.cover_image.as_deref())),
        (
            "cover_image_url",
            opt_str(project.cover_image_url.as_deref()),
        ),
        (
            "logo_props",
            DrfValue::JsonText(project.logo_props.as_str()),
        ),
        ("description", DrfValue::Str(&project.description)),
    ])
}

fn state_value(state: &StateData) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(state.id)),
        ("name", DrfValue::Str(&state.name)),
        ("color", DrfValue::Str(&state.color)),
        ("group", DrfValue::Str(&state.group)),
    ])
}

fn label_value(label: &LabelData) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("parent", opt_uuid(label.parent_id)),
        ("name", DrfValue::Str(&label.name)),
        ("color", DrfValue::Str(&label.color)),
        ("id", DrfValue::Uuid(label.id)),
        ("project_id", opt_uuid(label.project_id)),
        ("workspace_id", DrfValue::Uuid(label.workspace_id)),
        ("sort_order", DrfValue::Float(label.sort_order)),
    ])
}

fn reaction_value(reaction: &ReactionData) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(reaction.id)),
        ("actor", DrfValue::Uuid(reaction.actor)),
        ("issue", DrfValue::Uuid(reaction.issue)),
        ("reaction", DrfValue::Str(&reaction.reaction)),
        ("display_name", DrfValue::Str(&reaction.display_name)),
    ])
}

fn link_value(link: &LinkData) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(link.id)),
        ("issue_id", DrfValue::Uuid(link.issue_id)),
        ("title", opt_str(link.title.as_deref())),
        ("url", DrfValue::Str(&link.url)),
        (
            "metadata",
            link.metadata
                .as_deref()
                .map_or(DrfValue::Null, DrfValue::JsonText),
        ),
        ("created_by_id", opt_uuid(link.created_by_id)),
        ("created_at", DrfValue::DateTime(link.created_at)),
    ])
}

fn attachment_value(attachment: &AttachmentData) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(attachment.id)),
        ("asset", DrfValue::Str(&attachment.asset)),
        (
            "attributes",
            DrfValue::JsonText(attachment.attributes.as_str()),
        ),
        ("created_by", opt_uuid(attachment.created_by)),
        ("updated_at", DrfValue::DateTime(attachment.updated_at)),
        ("updated_by", opt_uuid(attachment.updated_by)),
        ("asset_url", opt_str(attachment.asset_url.as_deref())),
    ])
}

fn intake_value(intake: &IntakeData) -> DrfValue<'_> {
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(intake.id)),
        ("status", DrfValue::Int(intake.status)),
        ("duplicate_to", opt_uuid(intake.duplicate_to)),
        ("snoozed_till", opt_datetime(intake.snoozed_till)),
        ("source", opt_str(intake.source.as_deref())),
    ])
}

fn relation_value(relation: &RelationData, related_issue: bool) -> DrfValue<'_> {
    let mut entries: Vec<(&'static str, DrfValue<'_>)> = vec![
        ("id", DrfValue::Uuid(relation.id)),
        ("project_id", DrfValue::Uuid(relation.project_id)),
        ("sequence_id", DrfValue::Int(relation.sequence_id)),
        ("relation_type", DrfValue::Str(&relation.relation_type)),
        ("name", DrfValue::Str(&relation.name)),
    ];
    // `UUIDField(source="<issue>.state.id", read_only=True)`: a null state
    // raises `AttributeError` inside `get_attribute` and the read-only field
    // raises `SkipField`, so the key is absent rather than null.
    if let Some(state_id) = relation.state_id {
        entries.push(("state_id", DrfValue::Uuid(state_id)));
    }
    entries.push(("priority", DrfValue::Str(&relation.priority)));
    entries.push(("created_by", opt_uuid(relation.created_by)));
    entries.push(("created_at", DrfValue::DateTime(relation.created_at)));
    if related_issue {
        entries.push(("updated_by", opt_uuid(relation.updated_by)));
        entries.push(("updated_at", DrfValue::DateTime(relation.updated_at)));
    } else {
        entries.push(("updated_at", DrfValue::DateTime(relation.updated_at)));
        entries.push(("updated_by", opt_uuid(relation.updated_by)));
    }
    DrfValue::Object(entries)
}

fn labels_of(data: &AppExpansionData, issue_id: Uuid) -> &[LabelData] {
    data.labels
        .get(&issue_id)
        .map_or(&[], |labels| labels.as_slice())
}

fn assignees_of(data: &AppExpansionData, issue_id: Uuid) -> &[Uuid] {
    data.assignees
        .get(&issue_id)
        .map_or(&[], |assignees| assignees.as_slice())
}

/// `IssueStateSerializer(issue).data` as the `CycleIssueSerializer.issue_detail`
/// nested value.
fn issue_state_value<'a>(issue: &'a Issue, data: &'a AppExpansionData) -> DrfValue<'a> {
    let labels = labels_of(data, issue.id);
    let assignees = assignees_of(data, issue.id);
    let label_details = DrfValue::Array(
        labels
            .iter()
            .map(|label| {
                DrfValue::Object(vec![
                    ("id", DrfValue::Uuid(label.id)),
                    ("name", DrfValue::Str(&label.name)),
                    ("color", DrfValue::Str(&label.color)),
                ])
            })
            .collect(),
    );
    let state_detail = issue
        .state_id
        .and_then(|id| data.states.get(&id))
        .map_or(DrfValue::Null, state_value);
    let project_detail = data
        .projects
        .get(&issue.project_id)
        .map_or(DrfValue::Null, project_value);
    let assignee_details = DrfValue::Array(
        assignees
            .iter()
            .map(|id| data.users.get(id).map_or(DrfValue::Null, user_value))
            .collect(),
    );
    let description_binary = issue
        .description_binary
        .as_deref()
        .map_or(DrfValue::Null, |bytes| {
            use base64::Engine as _;
            DrfValue::String(base64::engine::general_purpose::STANDARD.encode(bytes))
        });
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(issue.id)),
        ("label_details", label_details),
        ("state_detail", state_detail),
        ("project_detail", project_detail),
        ("assignee_details", assignee_details),
        ("created_at", DrfValue::DateTime(issue.created_at)),
        ("updated_at", DrfValue::DateTime(issue.updated_at)),
        ("deleted_at", opt_datetime(issue.deleted_at)),
        (
            "point",
            issue
                .point
                .map_or(DrfValue::Null, |point| DrfValue::Int(i64::from(point))),
        ),
        ("name", DrfValue::Str(&issue.name)),
        (
            "description_json",
            DrfValue::JsonText(issue.description_json.as_str()),
        ),
        ("description_html", DrfValue::Str(&issue.description_html)),
        (
            "description_stripped",
            opt_str(issue.description_stripped.as_deref()),
        ),
        ("description_binary", description_binary),
        ("priority", DrfValue::Str(&issue.priority)),
        ("start_date", opt_date(issue.start_date)),
        ("target_date", opt_date(issue.target_date)),
        ("sequence_id", DrfValue::Int(i64::from(issue.sequence_id))),
        ("sort_order", DrfValue::Float(issue.sort_order)),
        ("completed_at", opt_datetime(issue.completed_at)),
        ("archived_at", opt_date(issue.archived_at)),
        ("is_draft", DrfValue::Bool(issue.is_draft)),
        ("external_source", opt_str(issue.external_source.as_deref())),
        ("external_id", opt_str(issue.external_id.as_deref())),
        ("created_by", opt_uuid(issue.created_by_id)),
        ("updated_by", opt_uuid(issue.updated_by_id)),
        ("project", DrfValue::Uuid(issue.project_id)),
        ("workspace", DrfValue::Uuid(issue.workspace_id)),
        ("parent", opt_uuid(issue.parent_id)),
        ("state", opt_uuid(issue.state_id)),
        ("estimate_point", opt_uuid(issue.estimate_point_id)),
        ("type", opt_uuid(issue.type_id)),
        (
            "assignees",
            DrfValue::Array(assignees.iter().copied().map(DrfValue::Uuid).collect()),
        ),
        (
            "labels",
            DrfValue::Array(
                labels
                    .iter()
                    .map(|label| DrfValue::Uuid(label.id))
                    .collect(),
            ),
        ),
    ])
}

fn cycle_value<'a>(cycle: &'a CycleData, data: &'a AppExpansionData) -> DrfValue<'a> {
    let issue_detail = data
        .full_issues
        .get(&cycle.issue_id)
        .map_or(DrfValue::Null, |issue| issue_state_value(issue, data));
    DrfValue::Object(vec![
        ("id", DrfValue::Uuid(cycle.id)),
        ("issue_detail", issue_detail),
        ("created_at", DrfValue::DateTime(cycle.created_at)),
        ("updated_at", DrfValue::DateTime(cycle.updated_at)),
        ("deleted_at", opt_datetime(cycle.deleted_at)),
        ("created_by", opt_uuid(cycle.created_by)),
        ("updated_by", opt_uuid(cycle.updated_by)),
        ("project", DrfValue::Uuid(cycle.project)),
        ("workspace", DrfValue::Uuid(cycle.workspace)),
        ("issue", DrfValue::Uuid(cycle.issue_id)),
        ("cycle", DrfValue::Uuid(cycle.cycle)),
    ])
}

/// The `expand=` replacements for one issue, in request order, for the app
/// `DynamicBaseSerializer` pipeline.
pub(crate) fn values<'a>(
    data: &'a AppExpansionData,
    key: &IssueKey,
    base_fields: &[&str],
    requested: &'a [&'a str],
) -> Vec<Expansion<'a>> {
    let mut values = Vec::with_capacity(requested.len());
    for &name in requested {
        let value = match name {
            // Mapper names that resolve against an attribute `Issue` has.
            "workspace" => key
                .workspace_id
                .and_then(|id| data.workspaces.get(&id))
                .map_or(DrfValue::Null, workspace_value),
            "project" => data
                .projects
                .get(&key.project_id)
                .map_or(DrfValue::Null, project_value),
            "state" => key
                .state_id
                .and_then(|id| data.states.get(&id))
                .map_or(DrfValue::Null, state_value),
            "created_by" => key
                .created_by_id
                .and_then(|id| data.users.get(&id))
                .map_or(DrfValue::Null, user_value),
            "updated_by" => key
                .updated_by_id
                .and_then(|id| data.users.get(&id))
                .map_or(DrfValue::Null, user_value),
            "parent" => key.parent_id.and_then(|id| data.parents.get(&id)).map_or(
                DrfValue::Null,
                |parent| {
                    DrfValue::Object(vec![
                        ("id", DrfValue::Uuid(parent.id)),
                        ("sequence_id", DrfValue::Int(parent.sequence_id)),
                        ("project_id", DrfValue::Uuid(parent.project_id)),
                    ])
                },
            ),
            "assignees" => DrfValue::Array(
                assignees_of(data, key.id)
                    .iter()
                    .map(|id| data.users.get(id).map_or(DrfValue::Null, user_value))
                    .collect(),
            ),
            "labels" => DrfValue::Array(labels_of(data, key.id).iter().map(label_value).collect()),
            "issue_reactions" => DrfValue::Array(
                data.reactions
                    .get(&key.id)
                    .map_or(&[][..], |items| items.as_slice())
                    .iter()
                    .map(reaction_value)
                    .collect(),
            ),
            "issue_link" => DrfValue::Array(
                data.links
                    .get(&key.id)
                    .map_or(&[][..], |items| items.as_slice())
                    .iter()
                    .map(link_value)
                    .collect(),
            ),
            "issue_cycle" => DrfValue::Array(
                data.cycles
                    .get(&key.id)
                    .map_or(&[][..], |items| items.as_slice())
                    .iter()
                    .map(|cycle| cycle_value(cycle, data))
                    .collect(),
            ),
            "issue_relation" => DrfValue::Array(
                data.relations
                    .get(&key.id)
                    .map_or(&[][..], |items| items.as_slice())
                    .iter()
                    .map(|relation| relation_value(relation, false))
                    .collect(),
            ),
            "issue_related" => DrfValue::Array(
                data.related
                    .get(&key.id)
                    .map_or(&[][..], |items| items.as_slice())
                    .iter()
                    .map(|relation| relation_value(relation, true))
                    .collect(),
            ),
            "issue_intake" => DrfValue::Array(
                data.intakes
                    .get(&key.id)
                    .map_or(&[][..], |items| items.as_slice())
                    .iter()
                    .map(intake_value)
                    .collect(),
            ),
            // `issue_attachments` is not in the mapper, but the base class
            // always appends it last when requested (`base.py:171-188`).
            "issue_attachments" => DrfValue::Array(
                data.attachments
                    .get(&key.id)
                    .map_or(&[][..], |items| items.as_slice())
                    .iter()
                    .map(attachment_value)
                    .collect(),
            ),
            // Mapper names with no attribute on `Issue` (`user`,
            // `default_assignee`, `project_lead`, `issue`, `actor`,
            // `owned_by`, `members`, `sub_issues`) are left unresolved so
            // `write_injected` raises the AttributeError 500.
            other if plane_serializers::expand::is_expansion_name(other) => {
                continue;
            }
            // A requested serializer field that is not a mapper name is
            // replaced by `getattr(instance, "<name>_id", None)`.
            other if base_fields.contains(&other) => {
                if other == "estimate_point" {
                    opt_uuid(key.estimate_point_id)
                } else {
                    DrfValue::Null
                }
            }
            _ => continue,
        };
        values.push(Expansion { name, value });
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::lite::{LiteProject, LiteUser, LiteWorkspace};
    use plane_serializers::{DrfWriter, RenderCtx};
    use std::collections::HashMap;

    const UTC: chrono_tz::Tz = chrono_tz::UTC;

    fn render(value: &DrfValue<'_>) -> String {
        let mut writer = DrfWriter::new();
        value
            .write(&mut writer, &RenderCtx::full(&UTC))
            .expect("write");
        String::from_utf8(writer.into_vec()).expect("utf8")
    }

    fn fixture() -> (IssueKey, AppExpansionData) {
        let issue_id = Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid");
        let workspace_id = Uuid::parse_str("22222222-2222-4222-8222-222222222222").expect("uuid");
        let project_id = Uuid::parse_str("33333333-3333-4333-8333-333333333333").expect("uuid");
        let state_id = Uuid::parse_str("44444444-4444-4444-8444-444444444444").expect("uuid");
        let user_id = Uuid::parse_str("55555555-5555-4555-8555-555555555555").expect("uuid");
        let attachment_id = Uuid::parse_str("66666666-6666-4666-8666-666666666666").expect("uuid");
        let key = IssueKey {
            id: issue_id,
            workspace_id: Some(workspace_id),
            project_id,
            state_id: Some(state_id),
            parent_id: None,
            created_by_id: Some(user_id),
            updated_by_id: None,
            estimate_point_id: Some(
                Uuid::parse_str("77777777-7777-4777-8777-777777777777").expect("uuid"),
            ),
        };
        let mut data = AppExpansionData::default();
        data.workspaces.insert(
            workspace_id,
            LiteWorkspace {
                name: "Workspace".to_owned(),
                slug: "workspace".to_owned(),
                id: workspace_id,
                logo: None,
                logo_asset_id: None,
                logo_url: Some("/api/assets/v2/static/w/".to_owned()),
            },
        );
        data.projects.insert(
            project_id,
            LiteProject {
                id: project_id,
                identifier: "PROJ".to_owned(),
                name: "Project".to_owned(),
                cover_image: None,
                cover_image_asset_id: None,
                cover_image_url: Some("/api/assets/v2/static/p/".to_owned()),
                logo_props: plane_db::JsonText::new("{}"),
                description: "Description".to_owned(),
            },
        );
        data.users.insert(
            user_id,
            LiteUser {
                id: user_id,
                first_name: "Alice".to_owned(),
                last_name: "Anderson".to_owned(),
                avatar: String::new(),
                avatar_asset_id: None,
                avatar_url: Some("/api/assets/v2/static/u/".to_owned()),
                is_bot: false,
                display_name: "Alice A.".to_owned(),
                email: Some("alice@example.com".to_owned()),
                last_login_medium: "web".to_owned(),
            },
        );
        data.states.insert(
            state_id,
            StateData {
                id: state_id,
                name: "In Progress".to_owned(),
                color: "#000".to_owned(),
                group: "started".to_owned(),
            },
        );
        data.assignees.insert(issue_id, vec![user_id]);
        data.labels.insert(
            issue_id,
            vec![LabelData {
                id: Uuid::parse_str("88888888-8888-4888-8888-888888888888").expect("uuid"),
                name: "Bug".to_owned(),
                color: "#f00".to_owned(),
                parent_id: None,
                project_id: Some(project_id),
                workspace_id,
                sort_order: 65535.0,
            }],
        );
        data.attachments.insert(
            issue_id,
            vec![AttachmentData {
                id: attachment_id,
                asset: "file.png".to_owned(),
                attributes: "{}".to_owned(),
                created_by: None,
                updated_at: chrono::DateTime::<Utc>::from_timestamp(0, 0).expect("epoch"),
                updated_by: None,
                asset_url: Some("/api/assets/v2/static/a/".to_owned()),
            }],
        );
        (key, data)
    }

    #[test]
    fn mapper_names_resolve_to_their_nested_serializers() {
        let (key, data) = fixture();
        let requested = ["state", "created_by", "assignees", "workspace", "project"];
        let values = values(&data, &key, &[], &requested);
        let find = |name: &str| {
            values
                .iter()
                .find(|entry| entry.name == name)
                .map(|entry| render(&entry.value))
                .expect("resolved")
        };
        assert_eq!(
            find("state"),
            r##"{"id":"44444444-4444-4444-8444-444444444444","name":"In Progress","color":"#000","group":"started"}"##
        );
        assert_eq!(
            find("created_by"),
            r#"{"id":"55555555-5555-4555-8555-555555555555","first_name":"Alice","last_name":"Anderson","avatar":"","avatar_url":"/api/assets/v2/static/u/","is_bot":false,"display_name":"Alice A."}"#
        );
        assert_eq!(
            find("assignees"),
            r#"[{"id":"55555555-5555-4555-8555-555555555555","first_name":"Alice","last_name":"Anderson","avatar":"","avatar_url":"/api/assets/v2/static/u/","is_bot":false,"display_name":"Alice A."}]"#
        );
        assert_eq!(
            find("workspace"),
            r#"{"name":"Workspace","slug":"workspace","id":"22222222-2222-4222-8222-222222222222","logo_url":"/api/assets/v2/static/w/"}"#
        );
        assert_eq!(
            find("project"),
            r#"{"id":"33333333-3333-4333-8333-333333333333","identifier":"PROJ","name":"Project","cover_image":null,"cover_image_url":"/api/assets/v2/static/p/","logo_props":{},"description":"Description"}"#
        );
    }

    fn issue() -> Issue {
        let instant = chrono::DateTime::<Utc>::from_timestamp(1_780_000_000, 0).expect("instant");
        Issue {
            created_at: instant,
            updated_at: instant,
            created_by_id: None,
            updated_by_id: None,
            deleted_at: None,
            id: Uuid::parse_str("11111111-1111-4111-8111-111111111111").expect("uuid"),
            project_id: Uuid::parse_str("33333333-3333-4333-8333-333333333333").expect("uuid"),
            workspace_id: Uuid::parse_str("22222222-2222-4222-8222-222222222222").expect("uuid"),
            parent_id: None,
            state_id: Some(Uuid::parse_str("44444444-4444-4444-8444-444444444444").expect("uuid")),
            point: Some(2),
            estimate_point_id: None,
            name: "Issue".to_owned(),
            description_json: plane_db::JsonText::new("{}"),
            description_html: "<p>Issue</p>".to_owned(),
            description_stripped: Some("Issue".to_owned()),
            description_binary: None,
            priority: "none".to_owned(),
            start_date: None,
            target_date: None,
            sequence_id: 1,
            sort_order: 65535.0,
            completed_at: None,
            archived_at: None,
            is_draft: false,
            external_source: None,
            external_id: None,
            type_id: None,
        }
    }

    #[test]
    fn issue_cycle_issue_detail_follows_the_generated_field_order() {
        use plane_serializers::generated::app_issue::IssueStateSerializer;

        let (key, mut data) = fixture();
        data.full_issues.insert(key.id, issue());
        let instant = chrono::DateTime::<Utc>::from_timestamp(1_780_000_000, 0).expect("instant");
        data.cycles.insert(
            key.id,
            vec![CycleData {
                id: Uuid::parse_str("99999999-9999-4999-8999-999999999999").expect("uuid"),
                issue_id: key.id,
                created_at: instant,
                updated_at: instant,
                deleted_at: None,
                created_by: None,
                updated_by: None,
                project: key.project_id,
                workspace: key.workspace_id.expect("workspace"),
                cycle: Uuid::parse_str("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").expect("uuid"),
            }],
        );
        let values = values(&data, &key, &[], &["issue_cycle"]);
        let Some(Expansion {
            value: DrfValue::Array(items),
            ..
        }) = values.first()
        else {
            panic!("expected the issue_cycle array");
        };
        let Some(DrfValue::Object(cycle)) = items.first() else {
            panic!("expected a cycle object");
        };
        let cycle_keys: Vec<&str> = cycle.iter().map(|(key, _)| *key).collect();
        assert_eq!(
            cycle_keys,
            vec![
                "id",
                "issue_detail",
                "created_at",
                "updated_at",
                "deleted_at",
                "created_by",
                "updated_by",
                "project",
                "workspace",
                "issue",
                "cycle",
            ]
        );
        let Some((_, DrfValue::Object(issue_detail))) =
            cycle.iter().find(|(key, _)| *key == "issue_detail")
        else {
            panic!("expected issue_detail");
        };
        let keys: Vec<&str> = issue_detail.iter().map(|(key, _)| *key).collect();
        let expected: Vec<&str> = IssueStateSerializer::FIELDS
            .iter()
            .copied()
            .filter(|field| {
                !matches!(
                    *field,
                    "sub_issues_count" | "attachment_count" | "link_count"
                )
            })
            .collect();
        assert_eq!(keys, expected);
    }

    #[test]
    fn attachments_and_base_field_fallbacks_match_the_app_base_class() {
        let (key, data) = fixture();
        let requested = [
            "issue_attachments",
            "estimate_point",
            "name",
            "user",
            "unknown",
        ];
        let values = values(&data, &key, &["name", "estimate_point"], &requested);
        let by_name: HashMap<&str, &DrfValue<'_>> = values
            .iter()
            .map(|entry| (entry.name, &entry.value))
            .collect();
        assert_eq!(
            render(by_name["issue_attachments"]),
            r#"[{"id":"66666666-6666-4666-8666-666666666666","asset":"file.png","attributes":{},"created_by":null,"updated_at":"1970-01-01T00:00:00Z","updated_by":null,"asset_url":"/api/assets/v2/static/a/"}]"#
        );
        assert_eq!(
            render(by_name["estimate_point"]),
            r#""77777777-7777-4777-8777-777777777777""#
        );
        assert_eq!(render(by_name["name"]), "null");
        // `user` is a mapper name with no attribute on Issue (left unresolved
        // so `write_injected` raises the 500) and an unknown name is ignored.
        assert!(!by_name.contains_key("user"));
        assert!(!by_name.contains_key("unknown"));
    }
}
