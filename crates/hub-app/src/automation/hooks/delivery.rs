use super::{Binding, Fingerprint};
use hyper::{HeaderMap, StatusCode};
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub(super) fn one<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, StatusCode> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|value| value.to_str())
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if values.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(value)
}

#[derive(Deserialize)]
struct External {
    repository: String,
    event_kind: String,
}

#[derive(Deserialize)]
struct GitLab {
    object_kind: String,
    project: Project,
    object_attributes: Attributes,
}

#[derive(Deserialize)]
struct Project {
    id: u64,
    path_with_namespace: String,
    web_url: String,
}

#[derive(Deserialize)]
struct Attributes {
    state: Option<String>,
    status: Option<String>,
    target_project_id: Option<u64>,
}

pub(super) fn repository<'a>(
    route: &'a Binding,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<&'a str>, StatusCode> {
    if route.origin.is_empty() {
        let data: External = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
        if data.event_kind != route.kind {
            return Err(StatusCode::FORBIDDEN);
        }
        return route
            .repositories
            .iter()
            .find(|repo| **repo == data.repository)
            .map(|r| Some(r.as_str()))
            .ok_or(StatusCode::FORBIDDEN);
    }
    let Some(event) = one(headers, "x-gitlab-event")? else { return Err(StatusCode::BAD_REQUEST) };
    let expected = match route.kind.as_str() {
        "merge_request" => ("Merge Request Hook", "merge_request"),
        "failed_pipeline" => ("Pipeline Hook", "pipeline"),
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if event != expected.0 {
        return Err(StatusCode::FORBIDDEN);
    }
    let data: GitLab = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if data.object_kind != expected.1 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let project = &data.project;
    verify_instance(&route.origin, project, one(headers, "x-gitlab-instance")?)?;
    let id = project.id.to_string();
    let name = route
        .repositories
        .iter()
        .find(|r| **r == project.path_with_namespace || **r == id)
        .ok_or(StatusCode::FORBIDDEN)?;
    let fields = data.object_attributes;
    let relevant = match data.object_kind.as_str() {
        "merge_request" => {
            if fields.target_project_id.is_some_and(|target| target != project.id) {
                return Err(StatusCode::FORBIDDEN);
            }
            fields.state.as_deref().ok_or(StatusCode::BAD_REQUEST)? == "opened"
        }
        _ => fields.status.as_deref().ok_or(StatusCode::BAD_REQUEST)? == "failed",
    };
    Ok(relevant.then_some(name.as_str()))
}

fn verify_instance(
    origin: &str,
    project: &Project,
    header: Option<&str>,
) -> Result<(), StatusCode> {
    if let Some(raw) = header {
        // Some installations report only the instance host in this header. The
        // full relative URL root is always checked against project.web_url below.
        let instance =
            super::super::gitlab::instance_url(raw).map_err(|_| StatusCode::FORBIDDEN)?;
        let host =
            Url::parse(origin).map_err(|_| StatusCode::FORBIDDEN)?.origin().ascii_serialization();
        if instance != origin && instance != host {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    let path = &project.path_with_namespace;
    if path.len() > 1024
        || path.split('/').any(|p| {
            matches!(p, "" | "." | "..")
                || p.chars().any(|c| c.is_control() || matches!(c, '\\' | '?' | '#' | '%'))
        })
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let expected = Url::parse(&format!("{origin}/{path}")).map_err(|_| StatusCode::FORBIDDEN)?;
    let received = Url::parse(&project.web_url).map_err(|_| StatusCode::FORBIDDEN)?;
    if expected != received {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

pub(super) fn fingerprint(
    route: &Binding,
    repository: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<Fingerprint>, StatusCode> {
    // Older GitLab versions may omit delivery keys. Raw bodies include event data.
    // Generic notifications can legitimately share identical {repository,event_kind}
    // payloads across different events, so the sender supplies its own delivery key.
    let key = one(headers, "webhook-id")?.or(one(headers, "idempotency-key")?);
    let (kind, bytes) = if let Some(key) = key {
        if key.is_empty() || key.len() > 256 || !key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        (b"id".as_slice(), key.as_bytes())
    } else if route.origin.is_empty() {
        return Ok(None);
    } else {
        (b"payload".as_slice(), body)
    };
    let mut hash = Sha256::new();
    for field in [route.id.as_bytes(), repository.as_bytes(), kind, bytes] {
        hash.update(field.len().to_le_bytes());
        hash.update(field);
    }
    Ok(Some(hash.finalize().into()))
}
