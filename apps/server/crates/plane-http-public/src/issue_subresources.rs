// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! Work-item sub-resources on `/api/v1/`: links, comments, activities,
//! attachments and relations (routes 319–326 and 331–339).
//!
//! Python: `plane/api/views/issue.py:1189-2801`. Every list is a
//! `BasePaginator` page of the v1 serializer in `plane-serializers`' generated
//! `api_issue` module, except the attachment list, which is a bare array
//! (`issue.py:2171-2180`), and the relations object, which is one grouped dict
//! (`issue.py:2597-2662`).
//!
//! ## Guards
//!
//! Every view resolves the URL issue with `Issue.objects.get` (the soft-delete
//! manager: drafts, triage and archived rows are visible here) and then applies
//! `guest_cannot_view_issue` (`issue.py:215-219`), a 404 for a restricted
//! guest who did not create the issue. Comments, attachments and relations add
//! their own creator/admin rules on top; they are ported at their call sites.
//!
//! ## Pagination
//!
//! `BasePaginator.paginate` with no `order_by` keeps each queryset's own
//! ordering (`paginator.py:125-130`): `-created_at` for links and comments,
//! the sanitised `?order_by=` for activities (default `created_at`).

use std::collections::{HashMap, HashSet};

use deadpool_postgres::Client;
use plane_core::error::APPLICATION_JSON;
use plane_db::models::asset::FileAsset;
use plane_db::models::issue::{Issue, IssueActivity, IssueComment, IssueLink};
use plane_drf::error::ViewError;
use plane_drf::registry::{Registry, RegistryError};
use plane_drf::view::{BoxFuture, ViewCtx, ViewResponse};
use plane_query::paginator::{Cursor, OffsetWindow};
use plane_serializers::FieldValue;
use plane_serializers::generated::api_issue::{
    IssueActivitySerializer, IssueAttachmentSerializer, IssueCommentSerializer, IssueLinkSerializer,
};
use plane_serializers::generated::api_workspace::WorkspaceLiteSerializer;
use plane_serializers::{DrfValue, Expansion, Expansions, FilterMode};
use plane_storage::{PresignGet, RequestInfo};
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use crate::common::page;
use crate::common::render::{RequestRender, V1Context, expansions, user_lite_context};
use crate::issues::{self, guest_cannot_view, user_id};

/// `django.http.HttpResponseRedirect`'s content type.
const HTML_UTF8: &str = "text/html; charset=utf-8";

pub fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry
        .api_view("plane.api.views.issue.IssueLinkListCreateAPIEndpoint")?
        .method(http::Method::GET, link_list)?;
    registry
        .api_view("plane.api.views.issue.IssueLinkDetailAPIEndpoint")?
        .method(http::Method::GET, link_detail)?;
    registry
        .api_view("plane.api.views.issue.IssueCommentListCreateAPIEndpoint")?
        .method(http::Method::GET, comment_list)?;
    registry
        .api_view("plane.api.views.issue.IssueCommentDetailAPIEndpoint")?
        .method(http::Method::GET, comment_detail)?;
    registry
        .api_view("plane.api.views.issue.IssueActivityListAPIEndpoint")?
        .method(http::Method::GET, activity_list)?;
    registry
        .api_view("plane.api.views.issue.IssueActivityDetailAPIEndpoint")?
        .method(http::Method::GET, activity_detail)?;
    registry
        .api_view("plane.api.views.issue.IssueAttachmentListCreateAPIEndpoint")?
        .method(http::Method::GET, attachment_list)?;
    registry
        .api_view("plane.api.views.issue.IssueAttachmentDetailAPIEndpoint")?
        .method(http::Method::GET, attachment_get)?;
    registry
        .api_view("plane.api.views.issue.IssueRelationListCreateAPIEndpoint")?
        .method(http::Method::GET, relation_list)?;
    Ok(())
}

fn client<'a>(ctx: &'a ViewCtx<'a>) -> Result<&'a Client, ViewError> {
    plane_http_app::common::client(ctx)
}

fn kwarg_uuid(ctx: &ViewCtx<'_>, name: &str) -> Result<Uuid, ViewError> {
    Uuid::parse_str(ctx.kwarg(name).ok_or(ViewError::Key)?).map_err(|_| ViewError::Validation)
}

fn id_filters(ctx: &ViewCtx<'_>) -> Result<(String, Uuid, Uuid, Uuid), ViewError> {
    Ok((
        ctx.kwarg("slug").ok_or(ViewError::Key)?.to_owned(),
        kwarg_uuid(ctx, "project_id")?,
        kwarg_uuid(ctx, "issue_id")?,
        user_id(ctx)?,
    ))
}

/// `Issue.objects.get(workspace__slug=…, project_id=…, pk=issue_id)`
/// (`issue.py:1199-1203` and its siblings).
async fn issue_for_subresource(
    client: &Client,
    slug: &str,
    project_id: Uuid,
    issue_id: Uuid,
) -> Result<Issue, ViewError> {
    let sql = format!(
        "SELECT {} FROM issues \
         INNER JOIN workspaces ON issues.workspace_id = workspaces.id \
         WHERE issues.deleted_at IS NULL AND workspaces.slug = $1 \
           AND issues.project_id = $2 AND issues.id = $3",
        Issue::COLUMNS.replace("{alias}", "issues")
    );
    let row = client
        .query_opt(&sql, &[&slug, &project_id, &issue_id])
        .await
        .map_err(ViewError::from)?;
    let Some(row) = row else {
        return Err(ViewError::ObjectDoesNotExist);
    };
    Issue::from_row(&row, 0).map_err(ViewError::from)
}

fn not_found_work_item() -> ViewResponse {
    ViewResponse::raw(
        404,
        APPLICATION_JSON,
        br#"{"error":"Work item not found"}"#.to_vec(),
    )
}

fn permission_error(message: &str) -> ViewResponse {
    let body = plane_query::Json::object(vec![("error", plane_query::Json::string(message))]);
    ViewResponse::raw(403, APPLICATION_JSON, body.to_drf())
}

/// Run one page: append `LIMIT`/`OFFSET` after the caller's parameters, decode
/// the rows, then run the count statement.
async fn fetch_page<T>(
    ctx: &ViewCtx<'_>,
    client: &Client,
    sql: String,
    params: &[&(dyn ToSql + Sync)],
    total_sql: String,
    total_params: &[&(dyn ToSql + Sync)],
    decode: impl Fn(&tokio_postgres::Row) -> Result<T, ViewError>,
) -> Result<(Vec<T>, i64, OffsetWindow, Cursor, Cursor), ViewError> {
    let page = page::default_query(ctx)?;
    let window = OffsetWindow::new(&page, plane_query::paginator::MAX_LIMIT);
    let mut params: Vec<&(dyn ToSql + Sync)> = params.to_vec();
    let limit = window.row_limit() + 1;
    let offset = window.offset;
    params.push(&limit);
    params.push(&offset);
    let sql = format!("{sql} LIMIT ${} OFFSET ${}", params.len() - 1, params.len());
    let rows = client.query(&sql, &params).await.map_err(ViewError::from)?;
    let fetched = rows.len();
    let mut items = Vec::with_capacity(fetched.min(window.row_limit() as usize));
    for row in rows.iter().take(window.row_limit() as usize) {
        items.push(decode(row)?);
    }
    let (next, prev) = window.cursors(fetched);
    let total_row = client
        .query(&total_sql, total_params)
        .await
        .map_err(ViewError::from)?
        .into_iter()
        .next()
        .ok_or_else(|| ViewError::Unknown("count returned no row".to_owned()))?;
    let total: i64 = total_row.try_get(0).map_err(ViewError::from)?;
    Ok((items, total, window, next, prev))
}

fn render_array<T: plane_serializers::DrfSerialize>(
    ctx: &ViewCtx<'_>,
    items: &[T],
) -> Result<Vec<u8>, ViewError> {
    // `IssueAttachmentSerializer(issue_attachments, many=True)`
    // (`issue.py:2190`) is constructed without `fields=`/`expand=`, so the
    // request's query string is ignored; the active timezone still applies.
    let timezone = ctx.timezone.copied().unwrap_or(chrono_tz::UTC);
    plane_http_app::common::render_list(items, &plane_serializers::RenderCtx::full(&timezone))
}

/// The rows `expand=` may resolve for a sub-resource page.
#[derive(Default)]
struct SubExpansionSources {
    workspaces: HashMap<Uuid, plane_http_app::projects::lite::LiteWorkspace>,
    users: HashMap<Uuid, issues::UserLiteOwned>,
    projects: HashMap<Uuid, crate::labels::ProjectLite>,
    issues: HashMap<Uuid, issues::IssueBundle>,
}

#[allow(clippy::too_many_arguments)]
async fn load_sub_expansion_sources(
    client: &Client,
    requested: &[&str],
    user_ids: HashSet<Uuid>,
    workspace_ids: HashSet<Uuid>,
    project_ids: HashSet<Uuid>,
    issue_ids: HashSet<Uuid>,
) -> Result<SubExpansionSources, ViewError> {
    let workspaces = if requested.contains(&"workspace") {
        plane_http_app::projects::lite::load_workspaces(client, &workspace_ids).await?
    } else {
        HashMap::new()
    };
    let users = if requested
        .iter()
        .any(|name| matches!(*name, "created_by" | "updated_by" | "actor"))
    {
        let wanted: Vec<Uuid> = user_ids.into_iter().collect();
        issues::load_users(client, &wanted).await?
    } else {
        HashMap::new()
    };
    let projects = if requested.contains(&"project") {
        crate::labels::load_projects_with_urls(client, &project_ids).await?
    } else {
        HashMap::new()
    };
    let issues = if requested.contains(&"issue") {
        let wanted: Vec<Uuid> = issue_ids.into_iter().collect();
        issues::load_plain_issue_bundles(client, &wanted).await?
    } else {
        HashMap::new()
    };
    Ok(SubExpansionSources {
        workspaces,
        users,
        projects,
        issues,
    })
}

fn render_expanded<T: plane_serializers::DrfSerialize>(
    prepared: &RequestRender<'_>,
    item: &T,
    requested: &[&str],
    resolved: &[Expansion<'_>],
    id_of: impl Fn(&str) -> Option<Uuid>,
    v1: V1Context,
) -> Result<Vec<u8>, ViewError> {
    let values = expansions(requested, resolved, id_of);
    let render_ctx = prepared
        .render_ctx()
        .with_expansions(Expansions::new(requested, &values))
        .with_v1(v1);
    plane_serializers::render(item, &render_ctx).map_err(ViewError::from)
}

async fn render_links(
    ctx: &ViewCtx<'_>,
    client: &Client,
    links: &[IssueLink],
) -> Result<Vec<u8>, ViewError> {
    let requested = ctx.expand().unwrap_or_default();
    let mut user_ids = HashSet::new();
    let mut workspace_ids = HashSet::new();
    let mut project_ids = HashSet::new();
    let mut issue_ids = HashSet::new();
    for link in links {
        if requested.contains(&"created_by") {
            user_ids.extend(link.created_by_id);
        }
        if requested.contains(&"updated_by") {
            user_ids.extend(link.updated_by_id);
        }
        if requested.contains(&"workspace") {
            workspace_ids.insert(link.workspace_id);
        }
        if requested.contains(&"project") {
            project_ids.insert(link.project_id);
        }
        if requested.contains(&"issue") {
            issue_ids.insert(link.issue_id);
        }
    }
    let sources = load_sub_expansion_sources(
        client,
        &requested,
        user_ids,
        workspace_ids,
        project_ids,
        issue_ids,
    )
    .await?;
    let v1 = user_lite_context(ctx, client).await?;
    let prepared = RequestRender::from_ctx(ctx);
    let mut out = Vec::with_capacity(links.len() * 512 + 2);
    out.push(b'[');
    for (index, link) in links.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        let workspace =
            sources
                .workspaces
                .get(&link.workspace_id)
                .map(|row| WorkspaceLiteSerializer {
                    name: &row.name,
                    slug: &row.slug,
                    id: row.id,
                });
        let project = sources
            .projects
            .get(&link.project_id)
            .map(crate::labels::project_serializer);
        let created_by = link
            .created_by_id
            .and_then(|id| sources.users.get(&id))
            .map(issues::UserLiteOwned::serializer);
        let updated_by = link
            .updated_by_id
            .and_then(|id| sources.users.get(&id))
            .map(issues::UserLiteOwned::serializer);
        let issue = sources.issues.get(&link.issue_id).map(|b| b.serializer());
        let mut resolved: Vec<Expansion<'_>> = Vec::new();
        if let Some(workspace) = &workspace {
            resolved.push(Expansion {
                name: "workspace",
                value: DrfValue::nested(workspace),
            });
        }
        if let Some(project) = &project {
            resolved.push(Expansion {
                name: "project",
                value: DrfValue::nested(project),
            });
        }
        for (name, user) in [("created_by", &created_by), ("updated_by", &updated_by)] {
            if let Some(user) = user {
                resolved.push(Expansion {
                    name,
                    value: DrfValue::nested(user),
                });
            }
        }
        if let Some(issue) = &issue {
            resolved.push(Expansion {
                name: "issue",
                value: DrfValue::nested(issue),
            });
        }
        out.extend(render_expanded(
            &prepared,
            &issue_link_serializer(link),
            &requested,
            &resolved,
            |name| match name {
                "workspace" => Some(link.workspace_id),
                "project" => Some(link.project_id),
                "created_by" => link.created_by_id,
                "updated_by" => link.updated_by_id,
                _ => None,
            },
            v1,
        )?);
    }
    out.push(b']');
    Ok(out)
}

async fn render_link(
    ctx: &ViewCtx<'_>,
    client: &Client,
    link: &IssueLink,
) -> Result<Vec<u8>, ViewError> {
    let requested = ctx.expand().unwrap_or_default();
    let mut user_ids = HashSet::new();
    let mut workspace_ids = HashSet::new();
    let mut project_ids = HashSet::new();
    let mut issue_ids = HashSet::new();
    if requested.contains(&"created_by") {
        user_ids.extend(link.created_by_id);
    }
    if requested.contains(&"updated_by") {
        user_ids.extend(link.updated_by_id);
    }
    if requested.contains(&"workspace") {
        workspace_ids.insert(link.workspace_id);
    }
    if requested.contains(&"project") {
        project_ids.insert(link.project_id);
    }
    if requested.contains(&"issue") {
        issue_ids.insert(link.issue_id);
    }
    let sources = load_sub_expansion_sources(
        client,
        &requested,
        user_ids,
        workspace_ids,
        project_ids,
        issue_ids,
    )
    .await?;
    let v1 = user_lite_context(ctx, client).await?;
    let prepared = RequestRender::from_ctx(ctx);
    let workspace = sources
        .workspaces
        .get(&link.workspace_id)
        .map(|row| WorkspaceLiteSerializer {
            name: &row.name,
            slug: &row.slug,
            id: row.id,
        });
    let project = sources
        .projects
        .get(&link.project_id)
        .map(crate::labels::project_serializer);
    let created_by = link
        .created_by_id
        .and_then(|id| sources.users.get(&id))
        .map(issues::UserLiteOwned::serializer);
    let updated_by = link
        .updated_by_id
        .and_then(|id| sources.users.get(&id))
        .map(issues::UserLiteOwned::serializer);
    let issue = sources.issues.get(&link.issue_id).map(|b| b.serializer());
    let mut resolved: Vec<Expansion<'_>> = Vec::new();
    if let Some(workspace) = &workspace {
        resolved.push(Expansion {
            name: "workspace",
            value: DrfValue::nested(workspace),
        });
    }
    if let Some(project) = &project {
        resolved.push(Expansion {
            name: "project",
            value: DrfValue::nested(project),
        });
    }
    for (name, user) in [("created_by", &created_by), ("updated_by", &updated_by)] {
        if let Some(user) = user {
            resolved.push(Expansion {
                name,
                value: DrfValue::nested(user),
            });
        }
    }
    if let Some(issue) = &issue {
        resolved.push(Expansion {
            name: "issue",
            value: DrfValue::nested(issue),
        });
    }
    render_expanded(
        &prepared,
        &issue_link_serializer(link),
        &requested,
        &resolved,
        |name| match name {
            "workspace" => Some(link.workspace_id),
            "project" => Some(link.project_id),
            "created_by" => link.created_by_id,
            "updated_by" => link.updated_by_id,
            _ => None,
        },
        v1,
    )
}

async fn render_comments(
    ctx: &ViewCtx<'_>,
    client: &Client,
    items: &[CommentRow],
) -> Result<Vec<u8>, ViewError> {
    let requested = ctx.expand().unwrap_or_default();
    let mut user_ids = HashSet::new();
    let mut workspace_ids = HashSet::new();
    let mut project_ids = HashSet::new();
    let mut issue_ids = HashSet::new();
    for row in items {
        let comment = &row.comment;
        if requested.contains(&"created_by") {
            user_ids.extend(comment.created_by_id);
        }
        if requested.contains(&"updated_by") {
            user_ids.extend(comment.updated_by_id);
        }
        if requested.contains(&"actor") {
            user_ids.extend(comment.actor_id);
        }
        if requested.contains(&"workspace") {
            workspace_ids.insert(comment.workspace_id);
        }
        if requested.contains(&"project") {
            project_ids.insert(comment.project_id);
        }
        if requested.contains(&"issue") {
            issue_ids.insert(comment.issue_id);
        }
    }
    let sources = load_sub_expansion_sources(
        client,
        &requested,
        user_ids,
        workspace_ids,
        project_ids,
        issue_ids,
    )
    .await?;
    let v1 = user_lite_context(ctx, client).await?;
    let prepared = RequestRender::from_ctx(ctx);
    let render_ctx = prepared.render_ctx();
    // `expand=parent` resolves through `IssueLiteSerializer`, which reads
    // `sequence_id` off the `IssueComment` parent: a non-null parent is an
    // AttributeError (500), while a null one stays null. `fields=` removes
    // `parent` first, so a mask that excludes it never renders the field.
    if requested.contains(&"parent")
        && render_ctx.emits("parent", FilterMode::RemoveFields)
        && items.iter().any(|row| row.comment.parent_id.is_some())
    {
        return Err(ViewError::Unknown(
            "AttributeError: 'IssueComment' object has no attribute 'sequence_id'".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(items.len() * 512 + 2);
    out.push(b'[');
    for (index, row) in items.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        let comment = &row.comment;
        let attachments: Vec<&str> = comment.attachments.iter().map(String::as_str).collect();
        let workspace =
            sources
                .workspaces
                .get(&comment.workspace_id)
                .map(|row| WorkspaceLiteSerializer {
                    name: &row.name,
                    slug: &row.slug,
                    id: row.id,
                });
        let project = sources
            .projects
            .get(&comment.project_id)
            .map(crate::labels::project_serializer);
        let created_by = comment
            .created_by_id
            .and_then(|id| sources.users.get(&id))
            .map(issues::UserLiteOwned::serializer);
        let updated_by = comment
            .updated_by_id
            .and_then(|id| sources.users.get(&id))
            .map(issues::UserLiteOwned::serializer);
        let actor = comment
            .actor_id
            .and_then(|id| sources.users.get(&id))
            .map(issues::UserLiteOwned::serializer);
        let issue = sources
            .issues
            .get(&comment.issue_id)
            .map(|b| b.serializer());
        let mut resolved: Vec<Expansion<'_>> = Vec::new();
        if let Some(workspace) = &workspace {
            resolved.push(Expansion {
                name: "workspace",
                value: DrfValue::nested(workspace),
            });
        }
        if let Some(project) = &project {
            resolved.push(Expansion {
                name: "project",
                value: DrfValue::nested(project),
            });
        }
        for (name, user) in [
            ("created_by", &created_by),
            ("updated_by", &updated_by),
            ("actor", &actor),
        ] {
            if let Some(user) = user {
                resolved.push(Expansion {
                    name,
                    value: DrfValue::nested(user),
                });
            }
        }
        if let Some(issue) = &issue {
            resolved.push(Expansion {
                name: "issue",
                value: DrfValue::nested(issue),
            });
        }
        out.extend(render_expanded(
            &prepared,
            &comment_serializer(row, &attachments),
            &requested,
            &resolved,
            |name| match name {
                "workspace" => Some(comment.workspace_id),
                "project" => Some(comment.project_id),
                "created_by" => comment.created_by_id,
                "updated_by" => comment.updated_by_id,
                "actor" => comment.actor_id,
                "description" => comment.description_id,
                _ => None,
            },
            v1,
        )?);
    }
    out.push(b']');
    Ok(out)
}

async fn render_comment(
    ctx: &ViewCtx<'_>,
    client: &Client,
    row: &CommentRow,
) -> Result<Vec<u8>, ViewError> {
    let requested = ctx.expand().unwrap_or_default();
    let comment = &row.comment;
    let mut user_ids = HashSet::new();
    let mut workspace_ids = HashSet::new();
    let mut project_ids = HashSet::new();
    let mut issue_ids = HashSet::new();
    if requested.contains(&"created_by") {
        user_ids.extend(comment.created_by_id);
    }
    if requested.contains(&"updated_by") {
        user_ids.extend(comment.updated_by_id);
    }
    if requested.contains(&"actor") {
        user_ids.extend(comment.actor_id);
    }
    if requested.contains(&"workspace") {
        workspace_ids.insert(comment.workspace_id);
    }
    if requested.contains(&"project") {
        project_ids.insert(comment.project_id);
    }
    if requested.contains(&"issue") {
        issue_ids.insert(comment.issue_id);
    }
    let sources = load_sub_expansion_sources(
        client,
        &requested,
        user_ids,
        workspace_ids,
        project_ids,
        issue_ids,
    )
    .await?;
    let v1 = user_lite_context(ctx, client).await?;
    let prepared = RequestRender::from_ctx(ctx);
    let render_ctx = prepared.render_ctx();
    if requested.contains(&"parent")
        && render_ctx.emits("parent", FilterMode::RemoveFields)
        && comment.parent_id.is_some()
    {
        return Err(ViewError::Unknown(
            "AttributeError: 'IssueComment' object has no attribute 'sequence_id'".to_owned(),
        ));
    }
    let attachments: Vec<&str> = comment.attachments.iter().map(String::as_str).collect();
    let workspace =
        sources
            .workspaces
            .get(&comment.workspace_id)
            .map(|row| WorkspaceLiteSerializer {
                name: &row.name,
                slug: &row.slug,
                id: row.id,
            });
    let project = sources
        .projects
        .get(&comment.project_id)
        .map(crate::labels::project_serializer);
    let created_by = comment
        .created_by_id
        .and_then(|id| sources.users.get(&id))
        .map(issues::UserLiteOwned::serializer);
    let updated_by = comment
        .updated_by_id
        .and_then(|id| sources.users.get(&id))
        .map(issues::UserLiteOwned::serializer);
    let actor = comment
        .actor_id
        .and_then(|id| sources.users.get(&id))
        .map(issues::UserLiteOwned::serializer);
    let issue = sources
        .issues
        .get(&comment.issue_id)
        .map(|b| b.serializer());
    let mut resolved: Vec<Expansion<'_>> = Vec::new();
    if let Some(workspace) = &workspace {
        resolved.push(Expansion {
            name: "workspace",
            value: DrfValue::nested(workspace),
        });
    }
    if let Some(project) = &project {
        resolved.push(Expansion {
            name: "project",
            value: DrfValue::nested(project),
        });
    }
    for (name, user) in [
        ("created_by", &created_by),
        ("updated_by", &updated_by),
        ("actor", &actor),
    ] {
        if let Some(user) = user {
            resolved.push(Expansion {
                name,
                value: DrfValue::nested(user),
            });
        }
    }
    if let Some(issue) = &issue {
        resolved.push(Expansion {
            name: "issue",
            value: DrfValue::nested(issue),
        });
    }
    render_expanded(
        &prepared,
        &comment_serializer(row, &attachments),
        &requested,
        &resolved,
        |name| match name {
            "workspace" => Some(comment.workspace_id),
            "project" => Some(comment.project_id),
            "created_by" => comment.created_by_id,
            "updated_by" => comment.updated_by_id,
            "actor" => comment.actor_id,
            "description" => comment.description_id,
            _ => None,
        },
        v1,
    )
}

async fn render_activities(
    ctx: &ViewCtx<'_>,
    client: &Client,
    items: &[IssueActivity],
) -> Result<Vec<u8>, ViewError> {
    let requested = ctx.expand().unwrap_or_default();
    let mut user_ids = HashSet::new();
    let mut workspace_ids = HashSet::new();
    let mut project_ids = HashSet::new();
    let mut issue_ids = HashSet::new();
    for activity in items {
        if requested.contains(&"actor") {
            user_ids.extend(activity.actor_id);
        }
        if requested.contains(&"workspace") {
            workspace_ids.insert(activity.workspace_id);
        }
        if requested.contains(&"project") {
            project_ids.insert(activity.project_id);
        }
        if requested.contains(&"issue") {
            issue_ids.extend(activity.issue_id);
        }
    }
    let sources = load_sub_expansion_sources(
        client,
        &requested,
        user_ids,
        workspace_ids,
        project_ids,
        issue_ids,
    )
    .await?;
    let v1 = user_lite_context(ctx, client).await?;
    let prepared = RequestRender::from_ctx(ctx);
    let mut out = Vec::with_capacity(items.len() * 512 + 2);
    out.push(b'[');
    for (index, activity) in items.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        let attachments: Vec<&str> = activity.attachments.iter().map(String::as_str).collect();
        let workspace =
            sources
                .workspaces
                .get(&activity.workspace_id)
                .map(|row| WorkspaceLiteSerializer {
                    name: &row.name,
                    slug: &row.slug,
                    id: row.id,
                });
        let project = sources
            .projects
            .get(&activity.project_id)
            .map(crate::labels::project_serializer);
        let actor = activity
            .actor_id
            .and_then(|id| sources.users.get(&id))
            .map(issues::UserLiteOwned::serializer);
        let issue = activity
            .issue_id
            .and_then(|id| sources.issues.get(&id))
            .map(|b| b.serializer());
        let mut resolved: Vec<Expansion<'_>> = Vec::new();
        if let Some(workspace) = &workspace {
            resolved.push(Expansion {
                name: "workspace",
                value: DrfValue::nested(workspace),
            });
        }
        if let Some(project) = &project {
            resolved.push(Expansion {
                name: "project",
                value: DrfValue::nested(project),
            });
        }
        if let Some(actor) = &actor {
            resolved.push(Expansion {
                name: "actor",
                value: DrfValue::nested(actor),
            });
        }
        if let Some(issue) = &issue {
            resolved.push(Expansion {
                name: "issue",
                value: DrfValue::nested(issue),
            });
        }
        out.extend(render_expanded(
            &prepared,
            &activity_serializer(activity, &attachments),
            &requested,
            &resolved,
            |name| match name {
                "workspace" => Some(activity.workspace_id),
                "project" => Some(activity.project_id),
                "actor" => activity.actor_id,
                "issue_comment" => activity.issue_comment_id,
                _ => None,
            },
            v1,
        )?);
    }
    out.push(b']');
    Ok(out)
}

async fn render_activity(
    ctx: &ViewCtx<'_>,
    client: &Client,
    activity: &IssueActivity,
) -> Result<Vec<u8>, ViewError> {
    let requested = ctx.expand().unwrap_or_default();
    let mut user_ids = HashSet::new();
    let mut workspace_ids = HashSet::new();
    let mut project_ids = HashSet::new();
    let mut issue_ids = HashSet::new();
    if requested.contains(&"actor") {
        user_ids.extend(activity.actor_id);
    }
    if requested.contains(&"workspace") {
        workspace_ids.insert(activity.workspace_id);
    }
    if requested.contains(&"project") {
        project_ids.insert(activity.project_id);
    }
    if requested.contains(&"issue") {
        issue_ids.extend(activity.issue_id);
    }
    let sources = load_sub_expansion_sources(
        client,
        &requested,
        user_ids,
        workspace_ids,
        project_ids,
        issue_ids,
    )
    .await?;
    let v1 = user_lite_context(ctx, client).await?;
    let prepared = RequestRender::from_ctx(ctx);
    let attachments: Vec<&str> = activity.attachments.iter().map(String::as_str).collect();
    let workspace =
        sources
            .workspaces
            .get(&activity.workspace_id)
            .map(|row| WorkspaceLiteSerializer {
                name: &row.name,
                slug: &row.slug,
                id: row.id,
            });
    let project = sources
        .projects
        .get(&activity.project_id)
        .map(crate::labels::project_serializer);
    let actor = activity
        .actor_id
        .and_then(|id| sources.users.get(&id))
        .map(issues::UserLiteOwned::serializer);
    let issue = activity
        .issue_id
        .and_then(|id| sources.issues.get(&id))
        .map(|b| b.serializer());
    let mut resolved: Vec<Expansion<'_>> = Vec::new();
    if let Some(workspace) = &workspace {
        resolved.push(Expansion {
            name: "workspace",
            value: DrfValue::nested(workspace),
        });
    }
    if let Some(project) = &project {
        resolved.push(Expansion {
            name: "project",
            value: DrfValue::nested(project),
        });
    }
    if let Some(actor) = &actor {
        resolved.push(Expansion {
            name: "actor",
            value: DrfValue::nested(actor),
        });
    }
    if let Some(issue) = &issue {
        resolved.push(Expansion {
            name: "issue",
            value: DrfValue::nested(issue),
        });
    }
    render_expanded(
        &prepared,
        &activity_serializer(activity, &attachments),
        &requested,
        &resolved,
        |name| match name {
            "workspace" => Some(activity.workspace_id),
            "project" => Some(activity.project_id),
            "actor" => activity.actor_id,
            "issue_comment" => activity.issue_comment_id,
            _ => None,
        },
        v1,
    )
}

fn render_page(
    total: i64,
    window: &OffsetWindow,
    next: &Cursor,
    prev: &Cursor,
    count: usize,
    results: &[u8],
) -> Vec<u8> {
    let total_pages = plane_query::paginator::ceil_div(total, window.limit);
    let head = format!(
        "{{\"grouped_by\":null,\"sub_grouped_by\":null,\"total_count\":{total},\"next_cursor\":\"{next}\",\"prev_cursor\":\"{prev}\",\"next_page_results\":{},\"prev_page_results\":{},\"count\":{count},\"total_pages\":{total_pages},\"total_results\":{total},\"extra_stats\":null,\"results\":",
        next.has_results, prev.has_results,
    );
    let mut body = head.into_bytes();
    body.extend_from_slice(results);
    body.push(b'}');
    body
}

fn page_envelope(
    total: i64,
    window: &OffsetWindow,
    next: &Cursor,
    prev: &Cursor,
    count: usize,
    results: Vec<u8>,
) -> ViewResponse {
    ViewResponse::raw(
        200,
        APPLICATION_JSON,
        render_page(total, window, next, prev, count, &results),
    )
}

// ---------------------------------------------------------------------------
// Links (319/331, 320/332)
// ---------------------------------------------------------------------------

/// The `IssueLink` queryset of both link views (`issue.py:1206-1217`).
const LINK_FROM: &str = "FROM issue_links \
     INNER JOIN workspaces ON issue_links.workspace_id = workspaces.id \
     WHERE issue_links.deleted_at IS NULL AND workspaces.slug = $1 \
       AND issue_links.project_id = $2 AND issue_links.issue_id = $3 \
       AND EXISTS (SELECT 1 FROM project_members pm \
                   WHERE pm.project_id = issue_links.project_id \
                     AND pm.member_id = $4 AND pm.is_active) \
       AND NOT EXISTS (SELECT 1 FROM projects p \
                       WHERE p.id = issue_links.project_id \
                         AND p.archived_at IS NOT NULL)";

pub(crate) fn issue_link_serializer(link: &IssueLink) -> IssueLinkSerializer<'_> {
    IssueLinkSerializer {
        id: link.id,
        created_at: link.created_at,
        updated_at: link.updated_at,
        deleted_at: link.deleted_at,
        title: link.title.as_deref(),
        url: &link.url,
        metadata: Some(plane_serializers::PgJson::from_json_text(&link.metadata)),
        created_by: link.created_by_id,
        updated_by: link.updated_by_id,
        project: link.project_id,
        workspace: link.workspace_id,
        issue: link.issue_id,
    }
}

/// `IssueLinkListCreateAPIEndpoint.get` (`issue.py:1241-1252`).
pub fn link_list<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let client = client(ctx)?;
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "SELECT {} {LINK_FROM} ORDER BY issue_links.created_at DESC",
            IssueLink::COLUMNS.replace("{alias}", "issue_links")
        );
        let total_sql = format!("SELECT COUNT(*) {LINK_FROM}",);
        let (items, total, window, next, prev) = fetch_page(
            ctx,
            client,
            sql,
            &[&slug, &project_id, &issue_id, &user],
            total_sql,
            &[&slug, &project_id, &issue_id, &user],
            |row| IssueLink::from_row(row, 0).map_err(ViewError::from),
        )
        .await?;
        let results = render_links(ctx, client, &items).await?;
        Ok(page_envelope(
            total,
            &window,
            &next,
            &prev,
            items.len(),
            results,
        ))
    })
}

/// `IssueLinkDetailAPIEndpoint.get` (`issue.py:1352-1369`).
pub fn link_detail<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let pk = kwarg_uuid(ctx, "pk")?;
        let client = client(ctx)?;
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "SELECT {} {LINK_FROM} AND issue_links.id = $5",
            IssueLink::COLUMNS.replace("{alias}", "issue_links")
        );
        let params = [
            &slug as &(dyn ToSql + Sync),
            &project_id,
            &issue_id,
            &user,
            &pk,
        ];
        let row = client
            .query_opt(&sql, &params)
            .await
            .map_err(ViewError::from)?;
        let Some(row) = row else {
            return Err(ViewError::ObjectDoesNotExist);
        };
        let link = IssueLink::from_row(&row, 0).map_err(ViewError::from)?;
        Ok(ViewResponse::raw(
            200,
            APPLICATION_JSON,
            render_link(ctx, client, &link).await?,
        ))
    })
}

// ---------------------------------------------------------------------------
// Comments (321/333, 322/334)
// ---------------------------------------------------------------------------

struct CommentRow {
    comment: IssueComment,
    is_member: bool,
}

const COMMENT_FROM: &str = "FROM issue_comments \
     INNER JOIN workspaces ON issue_comments.workspace_id = workspaces.id \
     WHERE issue_comments.deleted_at IS NULL AND workspaces.slug = $1 \
       AND issue_comments.project_id = $2 AND issue_comments.issue_id = $3 \
       AND EXISTS (SELECT 1 FROM project_members pm \
                   WHERE pm.project_id = issue_comments.project_id \
                     AND pm.member_id = $4 AND pm.is_active) \
       AND NOT EXISTS (SELECT 1 FROM projects p \
                       WHERE p.id = issue_comments.project_id \
                         AND p.archived_at IS NOT NULL)";

fn comment_select() -> String {
    format!(
        "SELECT {}, EXISTS (SELECT 1 FROM project_members pm \
         WHERE pm.project_id = $2 AND pm.member_id = $4 AND pm.is_active \
           AND pm.deleted_at IS NULL) AS is_member {COMMENT_FROM}",
        IssueComment::COLUMNS.replace("{alias}", "issue_comments")
    )
}

fn comment_from_row(row: &tokio_postgres::Row) -> Result<CommentRow, ViewError> {
    Ok(CommentRow {
        comment: IssueComment::from_row(row, 0).map_err(ViewError::from)?,
        is_member: row
            .try_get(IssueComment::COLUMN_COUNT)
            .map_err(ViewError::from)?,
    })
}

fn comment_serializer<'a>(
    row: &'a CommentRow,
    attachments: &'a [&'a str],
) -> IssueCommentSerializer<'a> {
    comment_fields(&row.comment, FieldValue::value(row.is_member), attachments)
}

/// The same serializer without the `is_member` annotation: the write views
/// re-read the row through the default manager (`IssueComment.objects.get`),
/// so `BooleanField(read_only=True)` gets no attribute and DRF skips the key
/// (`issue.py:1620-1625`, `:1760-1765`).
pub(crate) fn comment_fields<'a>(
    comment: &'a IssueComment,
    is_member: FieldValue<bool>,
    attachments: &'a [&'a str],
) -> IssueCommentSerializer<'a> {
    IssueCommentSerializer {
        id: comment.id,
        is_member,
        created_at: comment.created_at,
        updated_at: comment.updated_at,
        deleted_at: comment.deleted_at,
        comment_html: &comment.comment_html,
        attachments,
        access: &comment.access,
        external_source: comment.external_source.as_deref(),
        external_id: comment.external_id.as_deref(),
        edited_at: comment.edited_at,
        created_by: comment.created_by_id,
        updated_by: comment.updated_by_id,
        project: comment.project_id,
        workspace: comment.workspace_id,
        description: comment.description_id,
        issue: comment.issue_id,
        actor: comment.actor_id,
        parent: comment.parent_id,
    }
}

/// `IssueCommentListCreateAPIEndpoint.get` (`issue.py:1517-1528`).
pub fn comment_list<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let client = client(ctx)?;
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "{} ORDER BY issue_comments.created_at DESC",
            comment_select()
        );
        let total_sql = format!("SELECT COUNT(*) {COMMENT_FROM}");
        let (items, total, window, next, prev) = fetch_page(
            ctx,
            client,
            sql,
            &[&slug, &project_id, &issue_id, &user],
            total_sql,
            &[&slug, &project_id, &issue_id, &user],
            comment_from_row,
        )
        .await?;
        let results = render_comments(ctx, client, &items).await?;
        Ok(page_envelope(
            total,
            &window,
            &next,
            &prev,
            items.len(),
            results,
        ))
    })
}

/// `IssueCommentDetailAPIEndpoint.get` (`issue.py:1676-1683`).
pub fn comment_detail<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let pk = kwarg_uuid(ctx, "pk")?;
        let client = client(ctx)?;
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!("{} AND issue_comments.id = $5", comment_select());
        let params = [
            &slug as &(dyn ToSql + Sync),
            &project_id,
            &issue_id,
            &user,
            &pk,
        ];
        let row = client
            .query_opt(&sql, &params)
            .await
            .map_err(ViewError::from)?;
        let Some(row) = row else {
            return Err(ViewError::ObjectDoesNotExist);
        };
        let item = comment_from_row(&row)?;
        Ok(ViewResponse::raw(
            200,
            APPLICATION_JSON,
            render_comment(ctx, client, &item).await?,
        ))
    })
}

// ---------------------------------------------------------------------------
// Activities (323/335, 324/336)
// ---------------------------------------------------------------------------

const ACTIVITY_FROM: &str = "FROM issue_activities \
     INNER JOIN workspaces ON issue_activities.workspace_id = workspaces.id \
     WHERE issue_activities.deleted_at IS NULL AND workspaces.slug = $1 \
       AND issue_activities.project_id = $2 AND issue_activities.issue_id = $3 \
       AND (issue_activities.field IS NULL \
            OR issue_activities.field NOT IN ('comment', 'vote', 'reaction', 'draft')) \
       AND EXISTS (SELECT 1 FROM project_members pm \
                   WHERE pm.project_id = issue_activities.project_id \
                     AND pm.member_id = $4 AND pm.is_active) \
       AND NOT EXISTS (SELECT 1 FROM projects p \
                       WHERE p.id = issue_activities.project_id \
                         AND p.archived_at IS NOT NULL)";

/// `ACTIVITY_ORDER_BY_ALLOWLIST` (`order_queryset.py:51-54`), default
/// `created_at`.
fn activity_order(ctx: &ViewCtx<'_>) -> String {
    const ALLOWED: [&str; 2] = ["created_at", "updated_at"];
    let value = ctx.query().get_or("order_by", "created_at");
    let descending = value.starts_with('-');
    let bare = if descending { &value[1..] } else { value };
    if bare.starts_with('-') || !ALLOWED.contains(&bare) {
        return "issue_activities.created_at ASC".to_owned();
    }
    format!(
        "issue_activities.{bare} {}",
        if descending { "DESC" } else { "ASC" }
    )
}

fn activity_serializer<'a>(
    activity: &'a IssueActivity,
    attachments: &'a [&'a str],
) -> IssueActivitySerializer<'a> {
    IssueActivitySerializer {
        id: activity.id,
        created_at: activity.created_at,
        updated_at: activity.updated_at,
        deleted_at: activity.deleted_at,
        verb: &activity.verb,
        field: activity.field.as_deref(),
        old_value: activity.old_value.as_deref(),
        new_value: activity.new_value.as_deref(),
        comment: &activity.comment,
        attachments,
        old_identifier: activity.old_identifier,
        new_identifier: activity.new_identifier,
        epoch: activity.epoch,
        project: activity.project_id,
        workspace: activity.workspace_id,
        issue: activity.issue_id,
        issue_comment: activity.issue_comment_id,
        actor: activity.actor_id,
    }
}

/// `IssueActivityListAPIEndpoint.get` (`issue.py:1851-1880`).
pub fn activity_list<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let client = client(ctx)?;
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "SELECT {} {ACTIVITY_FROM} ORDER BY {}",
            IssueActivity::COLUMNS.replace("{alias}", "issue_activities"),
            activity_order(ctx)
        );
        let total_sql = format!("SELECT COUNT(*) {ACTIVITY_FROM}");
        let (items, total, window, next, prev) = fetch_page(
            ctx,
            client,
            sql,
            &[&slug, &project_id, &issue_id, &user],
            total_sql,
            &[&slug, &project_id, &issue_id, &user],
            |row| IssueActivity::from_row(row, 0).map_err(ViewError::from),
        )
        .await?;
        let results = render_activities(ctx, client, &items).await?;
        Ok(page_envelope(
            total,
            &window,
            &next,
            &prev,
            items.len(),
            results,
        ))
    })
}

/// `IssueActivityDetailAPIEndpoint.get` (`issue.py:1912-1945`).
pub fn activity_detail<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let pk = kwarg_uuid(ctx, "pk")?;
        let client = client(ctx)?;
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "SELECT {} {ACTIVITY_FROM} AND issue_activities.id = $5 ORDER BY {}",
            IssueActivity::COLUMNS.replace("{alias}", "issue_activities"),
            activity_order(ctx)
        );
        let params = [
            &slug as &(dyn ToSql + Sync),
            &project_id,
            &issue_id,
            &user,
            &pk,
        ];
        let row = client
            .query_opt(&sql, &params)
            .await
            .map_err(ViewError::from)?;
        let Some(row) = row else {
            return Ok(ViewResponse::raw(
                404,
                APPLICATION_JSON,
                br#"{"message":"Activity not found.","code":"NOT_FOUND"}"#.to_vec(),
            ));
        };
        let activity = IssueActivity::from_row(&row, 0).map_err(ViewError::from)?;
        Ok(ViewResponse::raw(
            200,
            APPLICATION_JSON,
            render_activity(ctx, client, &activity).await?,
        ))
    })
}

// ---------------------------------------------------------------------------
// Attachments (325/337, 326/338)
// ---------------------------------------------------------------------------

pub(crate) fn attachment_serializer(asset: &FileAsset) -> IssueAttachmentSerializer<'_> {
    IssueAttachmentSerializer {
        id: asset.id,
        created_at: asset.created_at,
        updated_at: asset.updated_at,
        deleted_at: asset.deleted_at,
        attributes: Some(plane_serializers::PgJson::from_json_text(&asset.attributes)),
        asset: &asset.asset,
        entity_type: asset.entity_type.as_deref(),
        entity_identifier: asset.entity_identifier.as_deref(),
        is_deleted: asset.is_deleted,
        is_archived: asset.is_archived,
        external_id: asset.external_id.as_deref(),
        external_source: asset.external_source.as_deref(),
        size: asset.size,
        is_uploaded: asset.is_uploaded,
        storage_metadata: asset
            .storage_metadata
            .as_ref()
            .map(plane_serializers::PgJson::from),
        created_by: asset.created_by_id,
        updated_by: asset.updated_by_id,
        user: asset.user_id,
        workspace: asset.workspace_id,
        draft_issue: asset.draft_issue_id,
        project: asset.project_id,
        issue: asset.issue_id,
        comment: asset.comment_id,
        page: asset.page_id,
    }
}

/// `user_has_issue_permission(..., allow_creator=False)` (`issue.py:168-180`):
/// any active project member.
async fn is_active_project_member(
    client: &Client,
    project_id: Uuid,
    user: Uuid,
) -> Result<bool, ViewError> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM project_members \
             WHERE project_id = $1 AND member_id = $2 AND is_active \
               AND deleted_at IS NULL LIMIT 1",
            &[&project_id, &user],
        )
        .await
        .map_err(ViewError::from)?
        .is_some())
}

/// `IssueAttachmentListCreateAPIEndpoint.get` (`issue.py:2154-2180`): a bare
/// array of uploaded attachments, newest first.
pub fn attachment_list<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let client = client(ctx)?;
        if !is_active_project_member(client, project_id, user).await? {
            return Ok(permission_error(
                "You are not allowed to view these attachments",
            ));
        }
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "SELECT {} FROM file_assets \
             INNER JOIN workspaces ON file_assets.workspace_id = workspaces.id \
             WHERE file_assets.deleted_at IS NULL AND file_assets.issue_id = $3 \
               AND file_assets.entity_type = 'ISSUE_ATTACHMENT' \
               AND workspaces.slug = $1 AND file_assets.project_id = $2 \
               AND file_assets.is_uploaded \
             ORDER BY file_assets.created_at DESC",
            FileAsset::COLUMNS.replace("{alias}", "file_assets")
        );
        let rows = client
            .query(&sql, &[&slug, &project_id, &issue_id])
            .await
            .map_err(ViewError::from)?;
        let assets: Vec<FileAsset> = rows
            .iter()
            .map(|row| FileAsset::from_row(row, 0))
            .collect::<Result<_, _>>()
            .map_err(ViewError::from)?;
        let serializers: Vec<IssueAttachmentSerializer<'_>> =
            assets.iter().map(attachment_serializer).collect();
        Ok(ViewResponse::raw(
            200,
            APPLICATION_JSON,
            render_array(ctx, &serializers)?,
        ))
    })
}

/// `IssueAttachmentDetailAPIEndpoint.get` (`issue.py:2290-2334`).
pub fn attachment_get<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let pk = kwarg_uuid(ctx, "pk")?;
        let client = client(ctx)?;
        if !is_active_project_member(client, project_id, user).await? {
            return Ok(permission_error(
                "You are not allowed to download this attachment",
            ));
        }
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "SELECT {}, file_assets.attributes->>'name' FROM file_assets \
             INNER JOIN workspaces ON file_assets.workspace_id = workspaces.id \
             WHERE file_assets.deleted_at IS NULL AND workspaces.slug = $1 \
               AND file_assets.project_id = $2 AND file_assets.issue_id = $3 \
               AND file_assets.entity_type = 'ISSUE_ATTACHMENT' \
               AND file_assets.id = $4",
            FileAsset::COLUMNS.replace("{alias}", "file_assets")
        );
        let row = client
            .query_opt(&sql, &[&slug, &project_id, &issue_id, &pk])
            .await
            .map_err(ViewError::from)?;
        let Some(row) = row else {
            return Err(ViewError::ObjectDoesNotExist);
        };
        let asset = FileAsset::from_row(&row, 0).map_err(ViewError::from)?;
        if !asset.is_uploaded {
            return Ok(ViewResponse::raw(
                400,
                APPLICATION_JSON,
                br#"{"error":"The asset is not uploaded.","status":false}"#.to_vec(),
            ));
        }
        let filename: Option<String> = row
            .try_get(FileAsset::COLUMN_COUNT)
            .map_err(ViewError::from)?;
        let request = RequestInfo {
            scheme: if ctx.ctx.is_secure { "https" } else { "http" },
            host: ctx.ctx.header("host").unwrap_or_default(),
        };
        let storage =
            plane_storage::Storage::from_process_env(&ctx.settings.storage).map_err(|error| {
                ViewError::Unknown(format!("object storage is not configured: {error}"))
            })?;
        let signed = storage
            .request(request)
            .presign_get(PresignGet {
                key: &asset.asset,
                expiration: None,
                disposition: "attachment",
                filename: filename.as_deref(),
                content_type: None,
            })
            .await
            .map_err(|error| {
                ViewError::Unknown(format!("generating a presigned URL failed: {error}"))
            })?;
        Ok(ViewResponse::raw(302, HTML_UTF8, Vec::new()).with_header("Location", &signed))
    })
}

// ---------------------------------------------------------------------------
// Relations (339)
// ---------------------------------------------------------------------------

/// `visible_issue_q(request.user)` for the *other* side of a relation
/// (`issue.py:222-245`, `2584-2587`). `$2` is the user.
const VISIBLE_ISSUE: &str = "SELECT vi.id FROM issues vi \
     WHERE vi.deleted_at IS NULL AND \
       (EXISTS (SELECT 1 FROM project_members pm \
                WHERE pm.project_id = vi.project_id AND pm.member_id = $2 \
                  AND pm.is_active AND pm.deleted_at IS NULL AND pm.role > 5) \
        OR EXISTS (SELECT 1 FROM project_members pm \
                   INNER JOIN projects vp ON vp.id = pm.project_id \
                   WHERE pm.project_id = vi.project_id AND pm.member_id = $2 \
                     AND pm.is_active AND pm.deleted_at IS NULL AND pm.role = 5 \
                     AND vp.guest_view_all_features) \
        OR EXISTS (SELECT 1 FROM project_members pm \
                   INNER JOIN projects vp ON vp.id = pm.project_id \
                   WHERE pm.project_id = vi.project_id AND pm.member_id = $2 \
                     AND pm.is_active AND pm.deleted_at IS NULL AND pm.role = 5 \
                     AND NOT vp.guest_view_all_features AND vi.created_by_id = $2))";

/// `IssueRelationListCreateAPIEndpoint.get` (`issue.py:2573-2662`).
pub fn relation_list<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move {
        let (slug, project_id, issue_id, user) = id_filters(ctx)?;
        let client = client(ctx)?;
        let issue = issue_for_subresource(client, &slug, project_id, issue_id).await?;
        if guest_cannot_view(ctx, client, &slug, &issue).await? {
            return Ok(not_found_work_item());
        }
        let sql = format!(
            "SELECT relation_type, issue_id, related_issue_id, \
                    issues.project_id, related_issues.project_id \
             FROM issue_relations \
             INNER JOIN workspaces ON issue_relations.workspace_id = workspaces.id \
             INNER JOIN issues ON issues.id = issue_relations.issue_id \
             INNER JOIN issues related_issues ON related_issues.id = issue_relations.related_issue_id \
             WHERE issue_relations.deleted_at IS NULL AND workspaces.slug = $1 \
               AND ((issue_relations.issue_id = $3 \
                     AND issue_relations.related_issue_id IN ({VISIBLE_ISSUE})) \
                 OR (issue_relations.related_issue_id = $3 \
                     AND issue_relations.issue_id IN ({VISIBLE_ISSUE}))) \
             ORDER BY issue_relations.created_at DESC"
        );
        let rows = client
            .query(&sql, &[&slug, &user, &issue_id])
            .await
            .map_err(ViewError::from)?;
        Ok(ViewResponse::raw(
            200,
            APPLICATION_JSON,
            render_relations(&rows, issue_id),
        ))
    })
}

fn render_relations(rows: &[tokio_postgres::Row], issue_id: Uuid) -> Vec<u8> {
    use plane_query::Json;
    let mut response: Vec<(&str, Json)> = vec![
        ("blocking", Json::Array(Vec::new())),
        ("blocked_by", Json::Array(Vec::new())),
        ("duplicate", Json::Array(Vec::new())),
        ("relates_to", Json::Array(Vec::new())),
        ("start_after", Json::Array(Vec::new())),
        ("start_before", Json::Array(Vec::new())),
        ("finish_after", Json::Array(Vec::new())),
        ("finish_before", Json::Array(Vec::new())),
    ];
    let mut seen_duplicate: Vec<Uuid> = Vec::new();
    let mut seen_relates_to: Vec<Uuid> = Vec::new();
    for row in rows {
        let relation_type: String = row.get(0);
        let source: Uuid = row.get(1);
        let target: Uuid = row.get(2);
        let source_project: Uuid = row.get(3);
        let target_project: Uuid = row.get(4);
        let pair = |project: Uuid, issue: Uuid| {
            Json::object(vec![
                ("project_id", Json::string(project.to_string())),
                ("issue_id", Json::string(issue.to_string())),
            ])
        };
        let push = |response: &mut Vec<(&'static str, Json)>, key: &str, value: Json| {
            if let Some((_, Json::Array(items))) =
                response.iter_mut().find(|(name, _)| *name == key)
            {
                items.push(value);
            }
        };
        match relation_type.as_str() {
            "blocked_by" => {
                if target == issue_id {
                    push(&mut response, "blocking", pair(source_project, source));
                }
                if source == issue_id {
                    push(&mut response, "blocked_by", pair(target_project, target));
                }
            }
            "duplicate" => {
                if source == issue_id && !seen_duplicate.contains(&target) {
                    seen_duplicate.push(target);
                    push(&mut response, "duplicate", pair(target_project, target));
                }
                if target == issue_id && !seen_duplicate.contains(&source) {
                    seen_duplicate.push(source);
                    push(&mut response, "duplicate", pair(source_project, source));
                }
            }
            "relates_to" => {
                if source == issue_id && !seen_relates_to.contains(&target) {
                    seen_relates_to.push(target);
                    push(&mut response, "relates_to", pair(target_project, target));
                }
                if target == issue_id && !seen_relates_to.contains(&source) {
                    seen_relates_to.push(source);
                    push(&mut response, "relates_to", pair(source_project, source));
                }
            }
            "start_before" => {
                if target == issue_id {
                    push(&mut response, "start_after", pair(source_project, source));
                }
                if source == issue_id {
                    push(&mut response, "start_before", pair(target_project, target));
                }
            }
            "finish_before" => {
                if target == issue_id {
                    push(&mut response, "finish_after", pair(source_project, source));
                }
                if source == issue_id {
                    push(&mut response, "finish_before", pair(target_project, target));
                }
            }
            _ => {}
        }
    }
    Json::object(response).to_drf()
}
