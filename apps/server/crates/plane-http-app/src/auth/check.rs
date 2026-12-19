// Copyright (c) 2023-present Plane Software, Inc. and contributors
// SPDX-License-Identifier: AGPL-3.0-only
// See the LICENSE file for details.

//! `plane/authentication/views/{app,space}/check.py` — routes 377-378
//! `POST /auth/{spaces/}email-check/`.
//!
//! The two files are identical; the response is
//! `{"existing": bool, "status": "MAGIC_CODE" | "CREDENTIAL"}`, where
//! `MAGIC_CODE` needs SMTP configured **and** `ENABLE_MAGIC_LINK_LOGIN == "1"`
//! (an exact string compare, unlike the provider's `== "0"` gate) and, for an
//! existing user, an autoset password.
//!
//! Order matters: the instance gate (400), then the two configuration reads,
//! then the email checks. A missing or `null` email is `EMAIL_REQUIRED`; any
//! other non-string value goes through `str()` first, so `5` is
//! `INVALID_EMAIL`, not `EMAIL_REQUIRED`.

use http::Method;
use plane_auth::auth_flow::adapter::AdapterError;
use plane_auth::auth_flow::email::validate_email;
use plane_auth::auth_flow::error::{AuthErrorCode, AuthFlowError};
use plane_auth::auth_flow::instance;
use plane_core::Object;
use plane_drf::error::ViewError;
use plane_drf::parsers::Data;
use plane_drf::registry::{Registry, RegistryError};
use plane_drf::view::{BoxFuture, ViewCtx, ViewResponse};
use plane_serde::pyjson::{PyStr, Value as PyValue};
use serde_json::Value;

use super::queries;
use super::support;

/// Register both email-check routes.
pub fn register(registry: &mut Registry) -> Result<(), RegistryError> {
    registry
        .api_view("plane.authentication.views.app.check.EmailCheckEndpoint")?
        .method(Method::POST, app_check)?;
    registry
        .api_view("plane.authentication.views.space.check.EmailCheckSpaceEndpoint")?
        .method(Method::POST, space_check)?;
    Ok(())
}

/// 377 `POST /auth/email-check/`.
pub fn app_check<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move { email_check(ctx).await })
}

/// 378 `POST /auth/spaces/email-check/`.
pub fn space_check<'a>(ctx: &'a ViewCtx<'a>) -> BoxFuture<'a, Result<ViewResponse, ViewError>> {
    Box::pin(async move { email_check(ctx).await })
}

/// The body both views run.
///
/// # Errors
///
/// A database failure, or a rendering failure (both 500s in Django).
async fn email_check(ctx: &ViewCtx<'_>) -> Result<ViewResponse, ViewError> {
    let client = ctx.database().await?;
    if let Err(error) = instance::require_setup(client).await {
        return json_error(error);
    }
    let configuration = instance::email_check_configuration(client, ctx.settings).await?;

    // `email = request.data.get("email", False)`; `if not email:` is
    // `EMAIL_REQUIRED`, then `str(email).lower().strip()`.
    let email = check_email(ctx)?;
    let Some(email) = email else {
        return json_error(AdapterError::Auth(AuthFlowError::new(
            AuthErrorCode::EmailRequired,
        )));
    };
    // `validate_email(email)` then `email.encode()`: a lone surrogate in the
    // domain passes `validate_email` but cannot be sent to the database
    // (`check.py:70-77`).
    if email.has_surrogates() {
        return json_error(AdapterError::Auth(AuthFlowError::new(
            AuthErrorCode::InvalidEmail,
        )));
    }
    let lowered = email.to_string_lossy().to_lowercase();
    let email = python_strip(&lowered).to_string();
    if !validate_email(&email) {
        return json_error(AdapterError::Auth(AuthFlowError::new(
            AuthErrorCode::InvalidEmail,
        )));
    }

    let statement = queries::AUTH_EMAIL_CHECK_USER.prepare(client).await?;
    let existing_user = client.query_opt(&statement, &[&email]).await?;

    let magic_code = configuration.smtp_configured && configuration.magic_link_login_enabled;
    let (existing, status) = match existing_user {
        Some(row) => {
            let is_password_autoset: bool = row.get(0);
            (
                true,
                if is_password_autoset && magic_code {
                    "MAGIC_CODE"
                } else {
                    "CREDENTIAL"
                },
            )
        }
        None => (
            false,
            if magic_code {
                "MAGIC_CODE"
            } else {
                "CREDENTIAL"
            },
        ),
    };
    support::json_object(
        200,
        &Object::new()
            .field("existing", Value::Bool(existing))
            .field("status", status),
    )
}

/// `request.data.get("email", False)` after Python truthiness and `str()`:
/// `None` when the value is missing or falsy (which is `EMAIL_REQUIRED`).
///
/// A JSON `str` is returned verbatim as [`PyStr`] so a lone surrogate is not
/// silently replaced; every other value goes through `str()`.
fn check_email(ctx: &ViewCtx<'_>) -> Result<Option<PyStr>, ViewError> {
    let raw = match ctx.data()? {
        Data::Form(query) => query.get("email").map(PyStr::new),
        Data::Json(PyValue::Dict(dict)) => match dict.get("email") {
            None => None,
            Some(PyValue::Str(text)) => Some(text.clone()),
            Some(other) => {
                let value = support::pyjson_to_serde(other);
                return Ok(
                    support::truthy(Some(&value)).then(|| PyStr::new(&support::python_str(&value)))
                );
            }
        },
        Data::Json(_) => {
            return Err(ViewError::Unknown(
                "AttributeError: 'str' object has no attribute 'get'".to_string(),
            ));
        }
    };
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    // `str(email)` keeps a `str` as-is; lower/strip happen after the
    // truthiness test in the caller.
    Ok(Some(raw))
}

/// Python's `str.strip()`: `str.isspace()` counts U+001C..U+001F too.
fn python_strip(value: &str) -> &str {
    value.trim_matches(|character: char| {
        character.is_whitespace() || matches!(character, '\u{1c}'..='\u{1f}')
    })
}

/// `Response(exc.get_error_dict(), status=400)`.
fn json_error(error: AdapterError) -> Result<ViewResponse, ViewError> {
    match error {
        AdapterError::Auth(error) => support::json_object(400, &error.get_error_dict()),
        AdapterError::Internal(message) => Err(ViewError::Unknown(message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_strip_matches_cpythons_whitespace_classes() {
        assert_eq!(python_strip("  a@b.com \u{1f}"), "a@b.com");
        assert_eq!(python_strip("\u{a0}a@b.com\u{3000}"), "a@b.com");
        assert_eq!(python_strip("a\u{200b}b"), "a\u{200b}b");
    }

    #[test]
    fn a_lone_surrogate_string_is_still_non_empty() {
        // A WTF-8 lone surrogate decodes to U+FFFD with `to_string_lossy`,
        // which is why the raw `PyStr` is checked before the lossy conversion.
        let raw = PyStr::from_wtf8(vec![b'a', b'@', 0xed, 0xa0, 0x80]).expect("wtf-8");
        assert!(!raw.is_empty());
        assert!(raw.has_surrogates());
    }
}
