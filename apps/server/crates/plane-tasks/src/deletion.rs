// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `plane/bgtasks/deletion_task.py`: the soft-delete cascade and the nightly
//! hard delete.
//!
//! # `soft_delete_related_objects` (`deletion_task.py:17-105`)
//!
//! The task is a hand-written cascade, not Django's collector:
//!
//! 1. Load the instance through `all_objects` (an already-soft-deleted row
//!    still resolves; a missing one returns silently).
//! 2. For every **reverse** relation (`one_to_many`/`one_to_one`,
//!    `auto_created`, not concrete), in `_meta.get_fields()` order:
//!    * `DO_NOTHING`: skip — `issue_activities.issue`/`issue_comment` stay
//!      live when an issue or comment is soft-deleted.
//!    * `SET_NULL`: `getattr(instance, accessor).all().update(fk=None)`. The
//!      related manager subclasses the child's **default** manager, so the
//!      default manager's predicate applies (`deleted_at IS NULL`, plus
//!      `IssueManager`'/`StateManager`' extras).
//!    * everything else: resolve the related manager with
//!      `(manager="objects")` — the child's **named** `objects` manager, so
//!      `State.objects`' triage exclusion applies here — and for each row with
//!      `deleted_at IS NULL`, set `deleted_at = now()`, `save()` it (a full
//!      save: audit columns are cleared because a task has no current user,
//!      `auto_now` moves `updated_at`, and the model's own `save()` hook runs)
//!      and **recurse in process** (a direct call, not `.delay()`).
//! 3. Finally soft-delete the instance itself if it is still live.
//!
//! A failure inside one relation is logged to `plane.exception` and the loop
//! continues (`:102-105`); there is no transaction around the run, so each
//! statement commits on its own.
//!
//! # `hard_delete` (`deletion_task.py:113-193`)
//!
//! Eighteen `Model.all_objects.filter(deleted_at__lt=now - HARD_DELETE_AFTER_DAYS)`
//! steps first (`:138-180`), then the same filter for **every** model with a
//! `deleted_at` in `apps.get_models()` order (`:184-191`). `all_objects` is a
//! plain manager, so each step is a real `DELETE` with Django's collector: it
//! walks every reverse relation, cascades `CASCADE`, nulls `SET_NULL` and
//! leaves `DO_NOTHING` rows alone. One step is one transaction, so an earlier
//! step stays committed when a later one fails.
//!
//! ## The `DO_NOTHING` bug, reproduced
//!
//! `issue_activities.issue_id` and `.issue_comment_id` are `DO_NOTHING`
//! (`plane/db/models/issue.py:416,426`) and the database FK is
//! `DEFERRABLE INITIALLY DEFERRED` (verified on the dev database). Deleting a
//! soft-deleted issue whose project is still live therefore collects the issue
//! and its cascade but not its activity rows; the `DELETE` commits and the
//! deferred check raises `IntegrityError`. `hard_delete` has no `try`, so the
//! task fails, the earlier steps stay committed and steps 6-18 plus the final
//! sweep never run. `plans/CUTOVER.md` §6 says to reproduce this, not fix it;
//! the `difftest task` fixture `hard-delete-orphan.json` records the outcome.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use deadpool_postgres::Client;
use plane_db::JsonText;
use plane_jobs::worker::{HandlerError, JobContext, TaskRegistry};
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use crate::TaskContext;
use crate::model_graph::{self, Model, PrimaryKeyType};

pub const SOFT_DELETE_RELATED_OBJECTS: &str =
    "plane.bgtasks.deletion_task.soft_delete_related_objects";
pub const HARD_DELETE: &str = "plane.bgtasks.deletion_task.hard_delete";

/// The two task names this module registers.
pub const TASKS: &[&str] = &[SOFT_DELETE_RELATED_OBJECTS, HARD_DELETE];

/// `deletion_task.py:138-180`, in order.
const HARD_DELETE_STEPS: &[&str] = &[
    "db.workspace",
    "db.project",
    "db.cycle",
    "db.module",
    "db.issue",
    "db.page",
    "db.issueview",
    "db.label",
    "db.state",
    "db.issueactivity",
    "db.issuecomment",
    "db.issuelink",
    "db.issuereaction",
    "db.userfavorite",
    "db.moduleissue",
    "db.cycleissue",
    "db.estimate",
    "db.estimatepoint",
];

/// Register the two handlers.
pub fn register(registry: &mut TaskRegistry, context: Arc<TaskContext>) {
    let soft = Arc::clone(&context);
    registry.register(SOFT_DELETE_RELATED_OBJECTS, move |job| {
        handle_soft(Arc::clone(&soft), job)
    });
    registry.register(HARD_DELETE, move |job| {
        handle_hard(Arc::clone(&context), job)
    });
}

// ---------------------------------------------------------------------------
// soft_delete_related_objects
// ---------------------------------------------------------------------------

async fn handle_soft(_context: Arc<TaskContext>, job: JobContext) -> Result<(), HandlerError> {
    // The Python task has positional parameters, but a call site may bind them
    // by name (`.delay(app_label=..., ...)` binds either way); `difftest task`
    // sends kwargs, so accept both shapes.
    let args = crate::args(&job.payload);
    let kwargs = crate::kwargs(&job.payload);
    let text_arg = |index: usize, name: &str| -> Option<String> {
        args.and_then(|args| args.get(index))
            .and_then(|value| value.as_str())
            .map(str::to_owned)
            .or_else(|| {
                kwargs
                    .and_then(|kwargs| kwargs.get(name))
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            })
    };
    let (Some(app_label), Some(model_name)) = (text_arg(0, "app_label"), text_arg(1, "model_name"))
    else {
        return Err(HandlerError::fatal(
            "soft_delete_related_objects needs (app_label, model_name, instance_pk)",
        ));
    };
    let label = format!("{}.{}", app_label.to_lowercase(), model_name.to_lowercase());
    let Some(model) = model_graph::models().model(&label) else {
        // `apps.get_model` raises `LookupError` before the `try` loop.
        return Err(HandlerError::fatal(format!(
            "LookupError: no installed app with label {app_label} and model {model_name}"
        )));
    };
    let (_, pk_type) = pk_meta(model).map_err(|error| HandlerError::fatal(error.to_string()))?;
    let pk_arg = args
        .and_then(|args| args.get(2))
        .or_else(|| kwargs.and_then(|kwargs| kwargs.get("instance_pk")));
    let Some(instance_pk) = pk_arg.and_then(|value| parse_pk(pk_type, value)) else {
        return Err(HandlerError::fatal(
            "soft_delete_related_objects needs (app_label, model_name, instance_pk)",
        ));
    };
    cascade(&job.client, &label, instance_pk)
        .await
        .map_err(|error| HandlerError::fatal(format!("{error:?}")))
}

/// The typed primary key of a deletion target, derived from the model graph.
///
/// Python's ORM casts the task's `instance_pk` according to the model's PK
/// field; binding a bigint primary key as a UUID panics while decoding the
/// row (and a UUID bind cannot compare against a bigint column).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum PkValue {
    Uuid(Uuid),
    Integer(i64),
}

impl PkValue {
    /// The exact PostgreSQL type to bind for this value.
    fn bind(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Uuid(id) => id,
            Self::Integer(id) => id,
        }
    }

    fn kind(self) -> PrimaryKeyType {
        match self {
            Self::Uuid(_) => PrimaryKeyType::Uuid,
            Self::Integer(_) => PrimaryKeyType::Integer,
        }
    }
}

/// A homogeneous list of primary keys ready for `= ANY($1)`.
///
/// Keeping the two concrete `Vec` types instead of `Vec<PkValue>` makes the
/// array bind `uuid[]` or `bigint[]` according to the model's PK metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PkArray {
    Uuid(Vec<Uuid>),
    Integer(Vec<i64>),
}

impl PkArray {
    fn from_values(kind: PrimaryKeyType, values: &[PkValue]) -> Result<Self, DbError> {
        match kind {
            PrimaryKeyType::Uuid => {
                let mut ids = Vec::with_capacity(values.len());
                for value in values {
                    match value {
                        PkValue::Uuid(id) => ids.push(*id),
                        other => {
                            return Err(DbError::PrimaryKeyMismatch {
                                expected: kind,
                                found: other.kind(),
                            });
                        }
                    }
                }
                Ok(Self::Uuid(ids))
            }
            PrimaryKeyType::Integer => {
                let mut ids = Vec::with_capacity(values.len());
                for value in values {
                    match value {
                        PkValue::Integer(id) => ids.push(*id),
                        other => {
                            return Err(DbError::PrimaryKeyMismatch {
                                expected: kind,
                                found: other.kind(),
                            });
                        }
                    }
                }
                Ok(Self::Integer(ids))
            }
        }
    }

    fn bind(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Uuid(ids) => ids,
            Self::Integer(ids) => ids,
        }
    }

    fn chunks(&self, size: usize) -> PkChunks<'_> {
        PkChunks {
            array: self,
            start: 0,
            size: size.max(1),
        }
    }
}

struct PkChunks<'a> {
    array: &'a PkArray,
    start: usize,
    size: usize,
}

impl<'a> Iterator for PkChunks<'a> {
    type Item = PkBatch<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let total = match self.array {
            PkArray::Uuid(ids) => ids.len(),
            PkArray::Integer(ids) => ids.len(),
        };
        if self.start >= total {
            return None;
        }
        let end = (self.start + self.size).min(total);
        let batch = match self.array {
            PkArray::Uuid(ids) => PkBatch::Uuid(&ids[self.start..end]),
            PkArray::Integer(ids) => PkBatch::Integer(&ids[self.start..end]),
        };
        self.start = end;
        Some(batch)
    }
}

#[derive(Clone, Copy, Debug)]
enum PkBatch<'a> {
    Uuid(&'a [Uuid]),
    Integer(&'a [i64]),
}

impl PkBatch<'_> {
    fn bind(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Uuid(ids) => ids,
            Self::Integer(ids) => ids,
        }
    }
}

/// The model's primary-key column and typed binding kind.
fn pk_meta(model: &Model) -> Result<(&str, PrimaryKeyType), DbError> {
    let field = model
        .primary_key()
        .ok_or_else(|| DbError::UnsupportedPrimaryKey {
            model: model.label.clone(),
            kind: "<missing>".to_string(),
        })?;
    let kind = PrimaryKeyType::from_field_kind(&field.kind).ok_or_else(|| {
        DbError::UnsupportedPrimaryKey {
            model: model.label.clone(),
            kind: field.kind.clone(),
        }
    })?;
    Ok((field.column.as_str(), kind))
}

/// Decode a selected primary-key column according to the model's PK type.
fn decode_pk(
    row: &tokio_postgres::Row,
    kind: PrimaryKeyType,
    index: usize,
) -> Result<PkValue, DbError> {
    Ok(match kind {
        PrimaryKeyType::Uuid => PkValue::Uuid(row.try_get::<_, Uuid>(index)?),
        PrimaryKeyType::Integer => PkValue::Integer(row.try_get::<_, i64>(index)?),
    })
}

/// Decode the task's `instance_pk` argument for the target model's PK type.
fn parse_pk(kind: PrimaryKeyType, value: &serde_json::Value) -> Option<PkValue> {
    match kind {
        PrimaryKeyType::Uuid => value
            .as_str()
            .and_then(|text| Uuid::parse_str(text).ok())
            .map(PkValue::Uuid),
        PrimaryKeyType::Integer => match value {
            serde_json::Value::Number(number) => number.as_i64().map(PkValue::Integer),
            serde_json::Value::String(text) => {
                text.trim().parse::<i64>().ok().map(PkValue::Integer)
            }
            _ => None,
        },
    }
}

fn cascade_relation_query(
    child: &model_graph::Child,
    child_model: &Model,
) -> Result<(String, PrimaryKeyType), DbError> {
    let (pk_column, pk_type) = pk_meta(child_model)?;
    let filter = child_model.objects().predicate();
    let predicate = if filter.is_empty() {
        String::new()
    } else {
        format!(" AND {filter}")
    };
    let columns = if child_model.has_deleted_at {
        format!("{}, deleted_at", quote_ident(pk_column))
    } else {
        format!("{}, NULL::timestamptz", quote_ident(pk_column))
    };
    let sql = format!(
        "SELECT {columns} FROM {} WHERE {} = $1{predicate}",
        quote_ident(&child_model.table),
        quote_ident(&child.column)
    );
    Ok((sql, pk_type))
}

fn delete_roots_sql(model: &Model) -> Result<String, DbError> {
    let (pk_column, _) = pk_meta(model)?;
    Ok(format!(
        "SELECT {} FROM {} WHERE deleted_at < $1",
        quote_ident(pk_column),
        quote_ident(&model.table)
    ))
}

fn collect_children_query(
    child_model: &Model,
    column: &str,
) -> Result<(String, PrimaryKeyType), DbError> {
    let (pk_column, pk_type) = pk_meta(child_model)?;
    let sql = format!(
        "SELECT {} FROM {} WHERE {} = ANY($1)",
        quote_ident(pk_column),
        quote_ident(&child_model.table),
        quote_ident(column)
    );
    Ok((sql, pk_type))
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One call of the task: the instance's relations, then the instance itself.
/// The recursion is in-process (`:75-80,91-96`).
fn cascade<'a>(
    client: &'a Client,
    label: &'a str,
    pk: PkValue,
) -> BoxFuture<'a, Result<(), DbError>> {
    Box::pin(async move {
        let Some(model) = model_graph::models().model(label) else {
            return Err(DbError::UnknownModel(label.to_string()));
        };
        // `model_class.all_objects.get(pk=...)`: the row may be soft-deleted.
        let Some(deleted_at) = load_deleted_at(client, model, pk).await? else {
            // `except model_class.DoesNotExist: return`.
            return Ok(());
        };

        for child in &model.children {
            match child.on_delete.as_str() {
                // `soft_delete_related_objects` skips DO_NOTHING (`:47-48`).
                "DO_NOTHING" => continue,
                "SET_NULL" => {
                    let Some(child_model) = model_graph::models().model(&child.model) else {
                        continue;
                    };
                    let filter = child_model.default_policy().predicate();
                    if let Err(error) =
                        set_null(client, child_model, &child.column, pk, filter).await
                    {
                        tracing::error!(
                            target: "plane.exception",
                            relation = %child.accessor,
                            error = %error,
                            "Error handling relation"
                        );
                    }
                }
                _ => {
                    let Some(child_model) = model_graph::models().model(&child.model) else {
                        continue;
                    };
                    // Errors inside one relation are logged and skipped
                    // (`:102-105`), including errors from the recursion.
                    if let Err(error) = cascade_relation(client, child, child_model, pk).await {
                        tracing::error!(
                            target: "plane.exception",
                            relation = %child.accessor,
                            error = %error,
                            "Error handling relation"
                        );
                    }
                }
            }
        }

        // `if hasattr(instance, "deleted_at") and not instance.deleted_at`.
        if model.has_deleted_at && deleted_at.is_none() {
            save_soft_deleted(client, model, pk).await?;
            // The recursion happens after the save; nothing else changed.
        }
        Ok(())
    })
}

/// The CASCADE branch of the Python loop (`:63-96`).
async fn cascade_relation(
    client: &Client,
    child: &model_graph::Child,
    child_model: &Model,
    pk: PkValue,
) -> Result<(), DbError> {
    // `getattr(instance, related_name)(manager="objects").all()`: the child's
    // named `objects` manager, not its default manager.
    let (sql, child_pk_type) = cascade_relation_query(child, child_model)?;
    let rows = client.query(&sql, &[pk.bind()]).await?;
    // A row of a model without `deleted_at` is skipped without recursing
    // (`:70,86`), and a reverse one-to-one yields at most one row.
    if !child_model.has_deleted_at {
        return Ok(());
    }
    let rows = if child.one_to_one {
        rows.into_iter().take(1).collect()
    } else {
        rows
    };
    for row in rows {
        let deleted_at: Option<DateTime<Utc>> = row.try_get(1)?;
        if deleted_at.is_some() {
            continue;
        }
        let id = decode_pk(&row, child_pk_type, 0)?;
        save_soft_deleted(client, child_model, id).await?;
        cascade(client, &child.model, id).await?;
    }
    Ok(())
}

/// `queryset.update(fk=None)` for the `SET_NULL` branch (`:60-61`).
async fn set_null(
    client: &Client,
    child: &Model,
    column: &str,
    pk: PkValue,
    filter: &str,
) -> Result<(), DbError> {
    let predicate = if filter.is_empty() {
        String::new()
    } else {
        format!(" AND {filter}")
    };
    let sql = format!(
        "UPDATE {} SET {} = NULL WHERE {} = $1{}",
        quote_ident(&child.table),
        quote_ident(column),
        quote_ident(column),
        predicate
    );
    client.execute(&sql, &[pk.bind()]).await?;
    Ok(())
}

async fn load_deleted_at(
    client: &Client,
    model: &Model,
    pk: PkValue,
) -> Result<Option<Option<DateTime<Utc>>>, DbError> {
    let (pk_column, pk_type) = pk_meta(model)?;
    debug_assert_eq!(pk.kind(), pk_type);
    let pk_column = quote_ident(pk_column);
    let sql = if model.has_deleted_at {
        format!(
            "SELECT deleted_at FROM {} WHERE {pk_column} = $1",
            quote_ident(&model.table)
        )
    } else {
        format!(
            "SELECT NULL::timestamptz FROM {} WHERE {pk_column} = $1",
            quote_ident(&model.table)
        )
    };
    let row = client.query_opt(&sql, &[pk.bind()]).await?;
    match row {
        Some(row) => Ok(Some(row.try_get::<_, Option<DateTime<Utc>>>(0)?)),
        None => Ok(None),
    }
}

/// One full `save()` of a row whose `deleted_at` was just set.
///
/// A full save from a worker has no `crum` current user, so `BaseModel.save`
/// clears both audit columns (`plane/db/models/base.py:27-45`); `auto_now`
/// moves `updated_at`; every other column keeps its stored value, except the
/// model `save()` hooks that recompute a value from the row. Those run as a
/// second statement: the row's final state is the same, and none of the hooks
/// touches `updated_at` or the audit columns.
async fn save_soft_deleted(client: &Client, model: &Model, pk: PkValue) -> Result<(), DbError> {
    let table = quote_ident(&model.table);
    let (pk_column, pk_type) = pk_meta(model)?;
    debug_assert_eq!(pk.kind(), pk_type);
    let pk_column = quote_ident(pk_column);
    let now = Utc::now();
    client
        .execute(
            &format!(
                "UPDATE {table} SET deleted_at = $1, updated_at = $1, \
                 created_by_id = NULL, updated_by_id = NULL WHERE {pk_column} = $2"
            ),
            &[&now, pk.bind()],
        )
        .await?;

    match model.label.as_str() {
        "db.project" => {
            let row = client
                .query_one(
                    &format!("SELECT identifier FROM {table} WHERE {pk_column} = $1"),
                    &[pk.bind()],
                )
                .await?;
            let identifier: String = row.get(0);
            // `self.identifier = self.identifier.strip().upper()` (`:195`).
            let identifier = identifier.trim().to_uppercase();
            client
                .execute(
                    &format!("UPDATE {table} SET identifier = $1 WHERE {pk_column} = $2"),
                    &[&identifier, pk.bind()],
                )
                .await?;
        }
        "db.state" => {
            let row = client
                .query_one(
                    &format!("SELECT name FROM {table} WHERE {pk_column} = $1"),
                    &[pk.bind()],
                )
                .await?;
            let name: String = row.get(0);
            // `self.slug = slugify(self.name)` runs on every save
            // (`plane/db/models/state.py:117-119`).
            let slug = plane_db::hooks::state::slugify(&name);
            client
                .execute(
                    &format!("UPDATE {table} SET slug = $1 WHERE {pk_column} = $2"),
                    &[&slug, pk.bind()],
                )
                .await?;
        }
        "db.issue"
        | "db.page"
        | "db.pageversion"
        | "db.description"
        | "db.descriptionversion"
        | "db.sticky" => {
            let row = client
                .query_one(
                    &format!("SELECT description_html FROM {table} WHERE {pk_column} = $1"),
                    &[pk.bind()],
                )
                .await?;
            let html: Option<String> = row.get(0);
            let stripped = strip(html.as_deref());
            client
                .execute(
                    &format!("UPDATE {table} SET description_stripped = $1 WHERE {pk_column} = $2"),
                    &[&stripped, pk.bind()],
                )
                .await?;
        }
        "db.issuecomment" => {
            let row = client
                .query_one(
                    &format!("SELECT comment_html FROM {table} WHERE {pk_column} = $1"),
                    &[pk.bind()],
                )
                .await?;
            let html: String = row.get(0);
            // `strip_tags(comment_html) if comment_html != "" else ""`
            // (`plane/db/models/issue.py:487`).
            let stripped = if html.is_empty() {
                String::new()
            } else {
                plane_db::hooks::html::strip_tags(&html)
            };
            client
                .execute(
                    &format!("UPDATE {table} SET comment_stripped = $1 WHERE {pk_column} = $2"),
                    &[&stripped, pk.bind()],
                )
                .await?;
        }
        "db.issueview" => {
            let row = client
                .query_one(
                    &format!("SELECT filters FROM {table} WHERE {pk_column} = $1"),
                    &[pk.bind()],
                )
                .await?;
            let filters: JsonText = row.get(0);
            // `self.query = issue_filters(self.filters, "POST") if self.filters else {}`
            // (`plane/db/models/view.py:80-81`).
            let query = issue_view_query(&filters)?;
            client
                .execute(
                    &format!("UPDATE {table} SET query = $1 WHERE {pk_column} = $2"),
                    &[&query, pk.bind()],
                )
                .await?;
        }
        "db.draftissue" => {
            let row = client
                .query_one(
                    &format!(
                        "SELECT description_html, state_id, \
                                (SELECT \"group\" FROM states WHERE states.id = draft_issues.state_id) \
                         FROM {table} WHERE {pk_column} = $1"
                    ),
                    &[pk.bind()],
                )
                .await?;
            let html: Option<String> = row.get(0);
            let state_id: Option<Uuid> = row.get(1);
            let state_group: Option<String> = row.get(2);
            let stripped = strip(html.as_deref());
            client
                .execute(
                    &format!("UPDATE {table} SET description_stripped = $1 WHERE {pk_column} = $2"),
                    &[&stripped, pk.bind()],
                )
                .await?;
            // `DraftIssue.save` (`plane/db/models/draft.py:84-129`): a null
            // state is replaced by the project's default non-triage state, and
            // a non-null state recomputes `completed_at`.
            match state_id {
                None => {
                    let default_state: Option<Uuid> = client
                        .query_opt(
                            &format!(
                                "SELECT id FROM states WHERE project_id = \
                                     (SELECT project_id FROM draft_issues WHERE {pk_column} = $1) \
                               AND NOT is_triage AND deleted_at IS NULL \
                             ORDER BY \"default\" DESC, sequence ASC LIMIT 1"
                            ),
                            &[pk.bind()],
                        )
                        .await?
                        .map(|row| row.get(0));
                    client
                        .execute(
                            &format!("UPDATE {table} SET state_id = $1 WHERE {pk_column} = $2"),
                            &[&default_state, pk.bind()],
                        )
                        .await?;
                }
                Some(_) => {
                    if state_group.as_deref() == Some("completed") {
                        client
                            .execute(
                                &format!(
                                    "UPDATE {table} SET completed_at = $1 WHERE {pk_column} = $2"
                                ),
                                &[&now, pk.bind()],
                            )
                            .await?;
                    } else {
                        client
                            .execute(
                                &format!(
                                    "UPDATE {table} SET completed_at = NULL WHERE {pk_column} = $1"
                                ),
                                &[pk.bind()],
                            )
                            .await?;
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `html == "" or html is None ? NULL : strip_tags(html)`.
fn strip(html: Option<&str>) -> Option<String> {
    match html {
        None | Some("") => None,
        Some(html) => Some(plane_db::hooks::html::strip_tags(html)),
    }
}

/// `IssueView.save`'s `query` (`plane/db/models/view.py:80-81`).
fn issue_view_query(filters: &JsonText) -> Result<JsonText, DbError> {
    let value = plane_serde::pyjson::loads(filters.as_str().as_bytes(), "utf-8")
        .map_err(|error| DbError::Json(error.to_string()))?;
    if !plane_db::hooks::issue_view::truthy(&value) {
        return Ok(JsonText::new("{}"));
    }
    plane_db::hooks::issue_view::query_from_filters(&value, Utc::now().date_naive())
        .map_err(|error| DbError::Json(error.to_string()))
}

// ---------------------------------------------------------------------------
// hard_delete
// ---------------------------------------------------------------------------

async fn handle_hard(context: Arc<TaskContext>, job: JobContext) -> Result<(), HandlerError> {
    let days = context.settings.limits.hard_delete_after_days;
    for label in HARD_DELETE_STEPS {
        // Each line evaluates `timezone.now()` separately (`:138-180`).
        let cutoff = Utc::now() - Duration::days(days);
        delete_step(&job.client, label, cutoff)
            .await
            .map_err(|error| HandlerError::fatal(format!("hard_delete {label}: {error:?}")))?;
    }
    // `for model in apps.get_models(): if hasattr(model, "deleted_at")`
    // (`:184-191`).
    for label in model_graph::models().registry_order() {
        let Some(model) = model_graph::models().model(label) else {
            continue;
        };
        if !model.has_deleted_at {
            continue;
        }
        let cutoff = Utc::now() - Duration::days(days);
        delete_step(&job.client, &model.label, cutoff)
            .await
            .map_err(|error| HandlerError::fatal(format!("hard_delete {label}: {error:?}")))?;
    }
    Ok(())
}

/// One `Model.all_objects.filter(deleted_at__lt=cutoff).delete()`.
///
/// The collector runs in one transaction, like `Collector.delete`'s
/// `transaction.atomic(savepoint=False)`; the deferred FK checks fire at
/// commit, which is where the upstream `DO_NOTHING` bug surfaces.
async fn delete_step(client: &Client, label: &str, cutoff: DateTime<Utc>) -> Result<(), DbError> {
    let model = model_graph::models()
        .model(label)
        .ok_or_else(|| DbError::UnknownModel(label.to_string()))?;
    let (_, pk_type) = pk_meta(model)?;
    // `all_objects` is a plain manager, so only the explicit predicate applies.
    let sql = delete_roots_sql(model)?;
    let rows = client.query(&sql, &[&cutoff]).await?;
    let roots = rows
        .iter()
        .map(|row| decode_pk(row, pk_type, 0))
        .collect::<Result<Vec<_>, _>>()?;
    if roots.is_empty() {
        return Ok(());
    }

    // `Collector.delete` opens `transaction.atomic(savepoint=False)`; the
    // manual block is the same BEGIN/COMMIT around the collected statements.
    // The deferred FK checks fire at COMMIT, which is where the upstream
    // `DO_NOTHING` bug surfaces.
    client.batch_execute("BEGIN").await?;
    let result = async {
        let plan = collect(client, label, &roots).await?;
        apply_plan(client, plan).await
    }
    .await;
    match result {
        Ok(()) => {
            client.batch_execute("COMMIT").await?;
            Ok(())
        }
        Err(error) => {
            let _ = client.batch_execute("ROLLBACK").await;
            Err(error)
        }
    }
}

/// Django's `Collector.collect`: walk every reverse relation from the roots.
struct Plan {
    /// Rows to delete per table, in collection order: table, pk column, ids.
    deletes: Vec<(String, String, PkArray)>,
    /// `SET_NULL` column updates: `(child table, column, parent ids)`.
    nulls: Vec<(String, String, PkArray)>,
}

async fn collect(tx: &Client, label: &str, roots: &[PkValue]) -> Result<Plan, DbError> {
    let mut collected: BTreeMap<String, Vec<PkValue>> = BTreeMap::new();
    let mut seen: BTreeMap<String, BTreeSet<PkValue>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut pending: Vec<(String, Vec<PkValue>)> = vec![(label.to_string(), roots.to_vec())];
    let mut nulls: BTreeMap<(String, String, PrimaryKeyType), BTreeSet<PkValue>> = BTreeMap::new();

    while let Some((label, ids)) = pending.pop() {
        let Some(model) = model_graph::models().model(&label) else {
            continue;
        };
        let (_, pk_type) = pk_meta(model)?;
        let fresh: Vec<PkValue> = ids
            .into_iter()
            .filter(|id| seen.entry(label.clone()).or_default().insert(*id))
            .collect();
        if fresh.is_empty() {
            continue;
        }
        if !collected.contains_key(&label) {
            order.push(label.clone());
            collected.insert(label.clone(), Vec::new());
        }
        collected
            .get_mut(&label)
            .expect("inserted above")
            .extend(fresh.iter().copied());

        for child in &model.children {
            match child.on_delete.as_str() {
                "DO_NOTHING" => continue,
                "SET_NULL" => {
                    nulls
                        .entry((child.model.clone(), child.column.clone(), pk_type))
                        .or_default()
                        .extend(fresh.iter().copied());
                }
                _ => {
                    // `Collector.related_objects` uses `_base_manager`, which
                    // is unfiltered for every Plane model.
                    let Some(child_model) = model_graph::models().model(&child.model) else {
                        continue;
                    };
                    let (sql, child_pk_type) = collect_children_query(child_model, &child.column)?;
                    let args = PkArray::from_values(pk_type, &fresh)?;
                    let rows = tx.query(&sql, &[args.bind()]).await?;
                    let ids = rows
                        .iter()
                        .map(|row| decode_pk(row, child_pk_type, 0))
                        .collect::<Result<Vec<_>, _>>()?;
                    if !ids.is_empty() {
                        pending.push((child.model.clone(), ids));
                    }
                }
            }
        }
    }

    let mut deletes = Vec::with_capacity(order.len());
    for label in order {
        let Some(model) = model_graph::models().model(&label) else {
            continue;
        };
        let Some(ids) = collected.remove(&label) else {
            continue;
        };
        let (pk_column, pk_type) = pk_meta(model)?;
        let array = PkArray::from_values(pk_type, &ids)?;
        deletes.push((model.table.clone(), pk_column.to_string(), array));
    }
    let mut null_updates = Vec::with_capacity(nulls.len());
    for ((label, column, pk_type), ids) in nulls {
        let Some(model) = model_graph::models().model(&label) else {
            continue;
        };
        let values: Vec<PkValue> = ids.into_iter().collect();
        let array = PkArray::from_values(pk_type, &values)?;
        null_updates.push((model.table.clone(), column, array));
    }
    Ok(Plan {
        deletes,
        nulls: null_updates,
    })
}

async fn apply_plan(tx: &Client, plan: Plan) -> Result<(), DbError> {
    // Django applies `SET_NULL` updates before the deletes (the `field_updates`
    // loop in `django/db/models/deletion.py::Collector.delete`).
    for (table, column, ids) in plan.nulls {
        let sql = format!(
            "UPDATE {} SET {} = NULL WHERE {} = ANY($1)",
            quote_ident(&table),
            quote_ident(&column),
            quote_ident(&column)
        );
        for batch in ids.chunks(1000) {
            tx.execute(&sql, &[batch.bind()]).await?;
        }
    }
    for (table, pk_column, ids) in plan.deletes {
        let sql = format!(
            "DELETE FROM {} WHERE {} = ANY($1)",
            quote_ident(&table),
            quote_ident(&pk_column)
        );
        for batch in ids.chunks(1000) {
            tx.execute(&sql, &[batch.bind()]).await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Quote a table or column from the embedded graph. The value is a constant,
/// never request data, but `"group"` alone shows why quoting is not optional.
fn quote_ident(name: &str) -> String {
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push('"');
    for character in name.chars() {
        if character == '"' {
            quoted.push('"');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

#[derive(Debug, thiserror::Error)]
enum DbError {
    #[error(transparent)]
    Database(#[from] tokio_postgres::Error),
    #[error("unknown model {0}")]
    UnknownModel(String),
    #[error("json: {0}")]
    Json(String),
    #[error("model {model} has unsupported primary key kind {kind}")]
    UnsupportedPrimaryKey { model: String, kind: String },
    #[error("expected {expected:?} primary key, found {found:?}")]
    PrimaryKeyMismatch {
        expected: PrimaryKeyType,
        found: PrimaryKeyType,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hard_delete_steps_are_the_python_order() {
        // The Python task lives in the oracle (`apps/api` at the UPSTREAM.toml
        // pin), not in this checkout; `plane_oracle` locates its cache.
        let source = std::fs::read_to_string(
            plane_oracle::require_api().join("plane/bgtasks/deletion_task.py"),
        )
        .expect("deletion_task.py is in the oracle");
        let mut previous = 0;
        for label in HARD_DELETE_STEPS {
            let class = match *label {
                "db.workspace" => "Workspace.all_objects",
                "db.project" => "Project.all_objects",
                "db.cycle" => "Cycle.all_objects",
                "db.module" => "Module.all_objects",
                "db.issue" => "Issue.all_objects",
                "db.page" => "Page.all_objects",
                "db.issueview" => "IssueView.all_objects",
                "db.label" => "Label.all_objects",
                "db.state" => "State.all_objects",
                "db.issueactivity" => "IssueActivity.all_objects",
                "db.issuecomment" => "IssueComment.all_objects",
                "db.issuelink" => "IssueLink.all_objects",
                "db.issuereaction" => "IssueReaction.all_objects",
                "db.userfavorite" => "UserFavorite.all_objects",
                "db.moduleissue" => "ModuleIssue.all_objects",
                "db.cycleissue" => "CycleIssue.all_objects",
                "db.estimate" => "Estimate.all_objects",
                "db.estimatepoint" => "EstimatePoint.all_objects",
                other => panic!("unmapped step {other}"),
            };
            let at = source
                .find(class)
                .unwrap_or_else(|| panic!("{class} is missing from deletion_task.py"));
            assert!(
                at >= previous,
                "step {label} is out of order in deletion_task.py"
            );
            previous = at;
        }
    }

    #[test]
    fn every_hard_delete_step_names_a_known_model() {
        for label in HARD_DELETE_STEPS {
            let model = model_graph::models().model(label).expect(label);
            assert!(model.has_deleted_at, "{label} has no deleted_at");
        }
    }

    #[test]
    fn the_issue_activity_foreign_keys_are_do_nothing() {
        let activity = model_graph::models()
            .model("db.issueactivity")
            .expect("db.issueactivity");
        for column in ["issue_id", "issue_comment_id"] {
            let parent = activity
                .parents
                .iter()
                .find(|parent| parent.column == column)
                .unwrap_or_else(|| panic!("issue_activities.{column}"));
            assert_eq!(parent.on_delete, "DO_NOTHING");
        }
    }

    #[test]
    fn stripping_matches_the_python_condition() {
        assert_eq!(strip(None), None);
        assert_eq!(strip(Some("")), None);
        assert_eq!(strip(Some("<p>hi</p>")), Some("hi".to_string()));
    }

    #[test]
    fn quoting_escapes_double_quotes() {
        assert_eq!(quote_ident("group"), "\"group\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn primary_key_payloads_decode_by_model_type() {
        let project = model_graph::models()
            .model("db.project")
            .expect("db.project");
        assert_eq!(
            pk_meta(project).expect("db.project pk").1,
            PrimaryKeyType::Uuid
        );
        let project_id = Uuid::new_v4();
        assert_eq!(
            parse_pk(
                PrimaryKeyType::Uuid,
                &serde_json::json!(project_id.to_string())
            ),
            Some(PkValue::Uuid(project_id))
        );
        assert_eq!(
            parse_pk(PrimaryKeyType::Uuid, &serde_json::json!("not-a-uuid")),
            None
        );
        assert_eq!(parse_pk(PrimaryKeyType::Uuid, &serde_json::json!(7)), None);

        let identifier = model_graph::models()
            .model("db.projectidentifier")
            .expect("db.projectidentifier");
        assert_eq!(
            pk_meta(identifier).expect("db.projectidentifier pk").1,
            PrimaryKeyType::Integer
        );
        assert_eq!(
            parse_pk(PrimaryKeyType::Integer, &serde_json::json!(7)),
            Some(PkValue::Integer(7))
        );
        assert_eq!(
            parse_pk(PrimaryKeyType::Integer, &serde_json::json!("42")),
            Some(PkValue::Integer(42))
        );
        assert_eq!(
            parse_pk(PrimaryKeyType::Integer, &serde_json::json!("nope")),
            None
        );
    }

    #[test]
    fn typed_primary_keys_bind_with_their_postgres_types() {
        use tokio_postgres::types::Type;

        fn accepts(param: &(dyn ToSql + Sync), ty: &Type) -> bool {
            let mut buf = tokio_postgres::types::private::BytesMut::new();
            param.to_sql_checked(ty, &mut buf).is_ok()
        }

        let uuid_pk = PkValue::Uuid(Uuid::new_v4());
        assert!(accepts(uuid_pk.bind(), &Type::UUID));
        assert!(!accepts(uuid_pk.bind(), &Type::INT8));

        let int_pk = PkValue::Integer(7);
        assert!(accepts(int_pk.bind(), &Type::INT8));
        assert!(!accepts(int_pk.bind(), &Type::UUID));

        let uuids = PkArray::from_values(PrimaryKeyType::Uuid, &[uuid_pk]).expect("uuid array");
        assert!(accepts(uuids.bind(), &Type::UUID_ARRAY));
        assert!(!accepts(uuids.bind(), &Type::INT8_ARRAY));
        for batch in uuids.chunks(1000) {
            assert!(accepts(batch.bind(), &Type::UUID_ARRAY));
            assert!(!accepts(batch.bind(), &Type::INT8_ARRAY));
        }

        let ints = PkArray::from_values(PrimaryKeyType::Integer, &[int_pk]).expect("int array");
        assert!(accepts(ints.bind(), &Type::INT8_ARRAY));
        assert!(!accepts(ints.bind(), &Type::UUID_ARRAY));
        for batch in ints.chunks(1000) {
            assert!(accepts(batch.bind(), &Type::INT8_ARRAY));
            assert!(!accepts(batch.bind(), &Type::UUID_ARRAY));
        }

        assert!(PkArray::from_values(PrimaryKeyType::Uuid, &[int_pk]).is_err());
        assert!(PkArray::from_values(PrimaryKeyType::Integer, &[uuid_pk]).is_err());
    }

    #[test]
    fn project_cascade_queries_project_identifiers_as_bigint() {
        use tokio_postgres::types::Type;

        let graph = model_graph::models();
        let project = graph.model("db.project").expect("db.project");
        let child = project
            .children
            .iter()
            .find(|child| child.model == "db.projectidentifier")
            .expect("project_identifiers reverse relation");
        assert_eq!(child.column, "project_id");
        assert!(child.one_to_one);
        let child_model = graph
            .model("db.projectidentifier")
            .expect("db.projectidentifier");
        let (sql, child_pk_type) =
            cascade_relation_query(child, child_model).expect("cascade query");
        assert_eq!(child_pk_type, PrimaryKeyType::Integer);
        assert_eq!(
            sql,
            "SELECT \"id\", deleted_at FROM \"project_identifiers\" \
             WHERE \"project_id\" = $1 AND deleted_at IS NULL"
        );

        // The parent project id remains a UUID bind, while the child's primary
        // key is decoded/bound as a bigint.
        let (_, parent_pk_type) = pk_meta(project).expect("project pk");
        assert_eq!(parent_pk_type, PrimaryKeyType::Uuid);
        let parent_ids = PkArray::from_values(parent_pk_type, &[PkValue::Uuid(Uuid::new_v4())])
            .expect("project ids");
        let mut buf = tokio_postgres::types::private::BytesMut::new();
        assert!(
            parent_ids
                .bind()
                .to_sql_checked(&Type::UUID_ARRAY, &mut buf)
                .is_ok()
        );
        assert_eq!(child_model.pk_type(), Some(PrimaryKeyType::Integer));
        let child_ids =
            PkArray::from_values(child_pk_type, &[PkValue::Integer(11)]).expect("identifier ids");
        let mut buf = tokio_postgres::types::private::BytesMut::new();
        assert!(
            child_ids
                .bind()
                .to_sql_checked(&Type::INT8_ARRAY, &mut buf)
                .is_ok()
        );
    }

    #[test]
    fn hard_delete_uses_bigint_pks_for_project_identifiers() {
        use tokio_postgres::types::Type;

        let graph = model_graph::models();
        let identifier = graph
            .model("db.projectidentifier")
            .expect("db.projectidentifier");
        let (pk_column, pk_type) = pk_meta(identifier).expect("projectidentifier pk");
        assert_eq!(pk_column, "id");
        assert_eq!(pk_type, PrimaryKeyType::Integer);
        assert_eq!(
            delete_roots_sql(identifier).expect("root query"),
            "SELECT \"id\" FROM \"project_identifiers\" WHERE deleted_at < $1"
        );
        let (child_sql, child_pk_type) =
            collect_children_query(identifier, "project_id").expect("child query");
        assert_eq!(child_pk_type, PrimaryKeyType::Integer);
        assert_eq!(
            child_sql,
            "SELECT \"id\" FROM \"project_identifiers\" WHERE \"project_id\" = ANY($1)"
        );
        let ids = PkArray::from_values(pk_type, &[PkValue::Integer(7)]).expect("ids");
        let mut buf = tokio_postgres::types::private::BytesMut::new();
        assert!(
            ids.bind()
                .to_sql_checked(&Type::INT8_ARRAY, &mut buf)
                .is_ok()
        );

        // A UUID model keeps its old selection and binding.
        let project = graph.model("db.project").expect("db.project");
        assert_eq!(project.pk_type(), Some(PrimaryKeyType::Uuid));
        assert_eq!(
            delete_roots_sql(project).expect("project root query"),
            "SELECT \"id\" FROM \"projects\" WHERE deleted_at < $1"
        );

        // Every model the final hard-delete sweep touches has a supported PK.
        for model in graph.registry_models().filter(|model| model.has_deleted_at) {
            assert!(
                matches!(
                    model.pk_type(),
                    Some(PrimaryKeyType::Uuid | PrimaryKeyType::Integer)
                ),
                "{} has no supported primary key type",
                model.label
            );
        }
    }

    async fn test_client() -> Option<Client> {
        let url = match plane_db::schema_check::test_database_url() {
            Ok(Some(url)) => url,
            Ok(None) => {
                println!(
                    "deletion_db: skipped (PLANE_RS_TEST_DATABASE_URL is unset; \
                     set PLANE_RS_REQUIRE_DB_TESTS=1 to make this a failure)"
                );
                return None;
            }
            Err(message) => panic!("{message}"),
        };
        let config =
            <tokio_postgres::Config as std::str::FromStr>::from_str(&url).expect("Postgres URL");
        let manager = deadpool_postgres::Manager::new(config, tokio_postgres::NoTls);
        let pool = deadpool_postgres::Pool::builder(manager)
            .max_size(2)
            .build()
            .expect("pool");
        Some(pool.get().await.expect("connection"))
    }

    struct DbFixture {
        user: Uuid,
        workspace: Uuid,
        project: Uuid,
        identifiers: Vec<i64>,
    }

    impl DbFixture {
        async fn teardown(&self, client: &Client) {
            for id in &self.identifiers {
                client
                    .execute("DELETE FROM project_identifiers WHERE id = $1", &[id])
                    .await
                    .expect("delete a project identifier");
            }
            client
                .execute("DELETE FROM projects WHERE id = $1", &[&self.project])
                .await
                .expect("delete a project");
            client
                .execute("DELETE FROM workspaces WHERE id = $1", &[&self.workspace])
                .await
                .expect("delete a workspace");
            client
                .execute("DELETE FROM users WHERE id = $1", &[&self.user])
                .await
                .expect("delete a user");
        }
    }

    async fn db_fixture(client: &Client) -> DbFixture {
        let user = Uuid::new_v4();
        let now = Utc::now();
        client
            .execute(
                "INSERT INTO users (id, password, username, email, first_name, last_name, \
                 avatar, date_joined, created_at, updated_at, last_location, created_location, \
                 is_superuser, is_managed, is_password_expired, is_active, is_staff, \
                 is_email_verified, is_password_autoset, token, user_timezone, last_login_ip, \
                 last_logout_ip, last_login_medium, last_login_uagent, is_bot, display_name, \
                 is_email_valid, is_password_reset_required) \
                 VALUES ($1, 'x', $2, $3, '', '', '', $4, $4, $4, '', '', FALSE, FALSE, FALSE, \
                 TRUE, FALSE, FALSE, TRUE, $5, 'UTC', '', '', 'email', '', FALSE, '', FALSE, FALSE)",
                &[
                    &user,
                    &Uuid::new_v4().simple().to_string(),
                    &format!("deletion-{user}@example.com"),
                    &now,
                    &Uuid::new_v4().simple().to_string(),
                ],
            )
            .await
            .expect("insert a user");

        let workspace = Uuid::new_v4();
        client
            .execute(
                "INSERT INTO workspaces (id, created_at, updated_at, name, slug, owner_id, \
                 timezone, background_color) \
                 VALUES ($1, $2, $2, 'deletion', $3, $4, 'UTC', '#ffffff')",
                &[&workspace, &now, &format!("deletion-{workspace}"), &user],
            )
            .await
            .expect("insert a workspace");

        let project = Uuid::new_v4();
        client
            .execute(
                "INSERT INTO projects (id, created_at, updated_at, name, description, network, \
                 identifier, workspace_id, cycle_view, module_view, issue_views_view, page_view, \
                 intake_view, archive_in, close_in, logo_props, is_time_tracking_enabled, \
                 is_issue_type_enabled, guest_view_all_features, timezone, archived_at) \
                 VALUES ($1, $2, $2, $3, '', 2, $4, $5, TRUE, TRUE, TRUE, TRUE, TRUE, 30, 30, \
                 '{}', FALSE, FALSE, FALSE, 'UTC', NULL)",
                &[
                    &project,
                    &now,
                    &format!("deletion-{project}"),
                    &format!("DEL{}", &project.simple().to_string()[..8]),
                    &workspace,
                ],
            )
            .await
            .expect("insert a project");

        DbFixture {
            user,
            workspace,
            project,
            identifiers: Vec::new(),
        }
    }

    async fn insert_project_identifier(
        client: &Client,
        fixture: &mut DbFixture,
        deleted_at: Option<DateTime<Utc>>,
    ) -> i64 {
        let now = Utc::now();
        let name = format!("ID{}", &Uuid::new_v4().simple().to_string()[..8]);
        let row = client
            .query_one(
                "INSERT INTO project_identifiers (created_at, updated_at, created_by_id, \
                 updated_by_id, deleted_at, workspace_id, project_id, name) \
                 VALUES ($1, $1, $2, $2, $3, $4, $5, $6) RETURNING id",
                &[
                    &now,
                    &fixture.user,
                    &deleted_at,
                    &fixture.workspace,
                    &fixture.project,
                    &name,
                ],
            )
            .await
            .expect("insert a project identifier");
        let id: i64 = row.get(0);
        fixture.identifiers.push(id);
        id
    }

    #[tokio::test]
    async fn project_soft_delete_cascade_handles_bigint_project_identifier() {
        let Some(client) = test_client().await else {
            return;
        };
        let mut fixture = db_fixture(&client).await;
        let identifier_id = insert_project_identifier(&client, &mut fixture, None).await;
        client
            .execute(
                "UPDATE projects SET identifier = 'dlteabc' WHERE id = $1",
                &[&fixture.project],
            )
            .await
            .expect("lowercase project identifier");

        let result = cascade(&client, "db.project", PkValue::Uuid(fixture.project)).await;
        assert!(result.is_ok(), "cascade failed: {result:?}");

        let project_row = client
            .query_one(
                "SELECT deleted_at, identifier FROM projects WHERE id = $1",
                &[&fixture.project],
            )
            .await
            .expect("project row");
        let project_deleted_at: Option<DateTime<Utc>> = project_row.get(0);
        assert!(project_deleted_at.is_some(), "project was not soft-deleted");
        let project_identifier: String = project_row.get(1);
        assert_eq!(project_identifier, "DLTEABC");

        let row = client
            .query_one(
                "SELECT deleted_at, updated_at, created_by_id, updated_by_id \
                 FROM project_identifiers WHERE id = $1",
                &[&identifier_id],
            )
            .await
            .expect("project identifier row");
        let deleted_at: Option<DateTime<Utc>> = row.get(0);
        let updated_at: DateTime<Utc> = row.get(1);
        assert!(
            deleted_at.is_some(),
            "project identifier was not soft-deleted"
        );
        assert_eq!(deleted_at, Some(updated_at));
        let created_by: Option<Uuid> = row.get(2);
        let updated_by: Option<Uuid> = row.get(3);
        assert!(created_by.is_none(), "created_by_id was not cleared");
        assert!(updated_by.is_none(), "updated_by_id was not cleared");

        fixture.teardown(&client).await;
    }

    #[tokio::test]
    async fn hard_delete_steps_handle_bigint_project_identifiers() {
        let Some(client) = test_client().await else {
            return;
        };
        let cutoff = Utc::now() - Duration::days(30);
        let old = Utc::now() - Duration::days(60);

        // The bigint model as its own hard-delete root.
        let mut root_fixture = db_fixture(&client).await;
        let root_identifier =
            insert_project_identifier(&client, &mut root_fixture, Some(old)).await;
        delete_step(&client, "db.projectidentifier", cutoff)
            .await
            .expect("delete_step projectidentifier");
        let remaining: i64 = client
            .query_one(
                "SELECT count(*) FROM project_identifiers WHERE id = $1",
                &[&root_identifier],
            )
            .await
            .expect("count project identifier")
            .get(0);
        assert_eq!(remaining, 0);
        root_fixture.teardown(&client).await;

        // A UUID root whose collector cascades into the bigint child.
        let mut cascade_fixture = db_fixture(&client).await;
        let child_identifier = insert_project_identifier(&client, &mut cascade_fixture, None).await;
        client
            .execute(
                "UPDATE projects SET deleted_at = $1 WHERE id = $2",
                &[&old, &cascade_fixture.project],
            )
            .await
            .expect("age the project");
        delete_step(&client, "db.project", cutoff)
            .await
            .expect("delete_step project");
        let projects: i64 = client
            .query_one(
                "SELECT count(*) FROM projects WHERE id = $1",
                &[&cascade_fixture.project],
            )
            .await
            .expect("count project")
            .get(0);
        assert_eq!(projects, 0);
        let identifiers: i64 = client
            .query_one(
                "SELECT count(*) FROM project_identifiers WHERE id = $1",
                &[&child_identifier],
            )
            .await
            .expect("count project identifier")
            .get(0);
        assert_eq!(identifiers, 0);
        cascade_fixture.teardown(&client).await;
    }
}
