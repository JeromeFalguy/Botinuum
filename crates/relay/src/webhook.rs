use crate::{Result, unix_time};
use axum::http::{HeaderMap, StatusCode};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use subtle::ConstantTimeEq;
use url::Url;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Provider {
    Github,
    Gitlab,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Auth {
    GithubHmac,
    GitlabToken,
    GitlabSigning,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub spool: PathBuf,
    pub botinuum: PathBuf,
    pub routes: BTreeMap<String, Route>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route {
    provider: Provider,
    #[serde(deserialize_with = "parse_instance")]
    instance: Url,
    repository: String,
    actions: BTreeSet<String>,
    auth: Auth,
    secret_env: String,
    pub bot_dir: PathBuf,
    pub bot_db: Option<PathBuf>,
    pub trigger: String,
    reviewer_id: Option<u64>,
    #[serde(skip)]
    secret: Vec<u8>,
}

fn slug(value: &str, max_len: usize, dot: bool) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-') || (dot && c == b'.'))
}

fn check_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.port() != Some(0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn parse_instance<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Url, D::Error> {
    let source = String::deserialize(d)?;
    raw_url(&source).ok_or_else(|| serde::de::Error::custom("URL d’instance invalide"))
}

fn raw_url(value: &str) -> Option<Url> {
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Url::parse(value).ok().filter(check_url)
}

impl Config {
    pub fn load(path: &Path, load_secrets: bool) -> Result<Self> {
        let mut cfg: Self = serde_json::from_slice(&fs::read(path)?)?;
        if !cfg.spool.is_absolute() || !cfg.botinuum.is_absolute() || cfg.routes.is_empty() {
            return Err(
                "Indique des chemins absolus pour spool et botinuum, et au moins une route.".into(),
            );
        }
        for (name, route) in &mut cfg.routes {
            route
                .validate(name, load_secrets)
                .map_err(|e| format!("Route {name} : {e}"))?;
        }
        Ok(cfg)
    }

    pub fn secret_envs(&self) -> impl Iterator<Item = &str> {
        self.routes.values().map(|r| r.secret_env.as_str())
    }
}

impl Route {
    fn validate(&mut self, name: &str, load_secrets: bool) -> Result<()> {
        if !slug(name, 60, false) || !slug(&self.trigger, 60, false) {
            return Err("Nom de route ou de déclencheur invalide.".into());
        }
        if !self.bot_dir.is_absolute() || self.bot_db.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err("botDir et botDb doivent être des chemins absolus.".into());
        }
        if self.secret_env.is_empty()
            || !self
                .secret_env
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err("Nom de variable secretEnv invalide.".into());
        }
        let segments: Vec<_> = self.repository.split('/').collect();
        if segments.len() < 2
            || (self.provider == Provider::Github && segments.len() != 2)
            || segments
                .iter()
                .any(|s| !slug(s, 120, true) || matches!(*s, "." | ".."))
        {
            return Err("Chemin de dépôt invalide.".into());
        }
        let (actions, reviewing): (&[&str], &[&str]) = match (self.provider, self.auth) {
            (Provider::Github, Auth::GithubHmac) => (
                &[
                    "opened",
                    "reopened",
                    "ready_for_review",
                    "review_requested",
                    "synchronize",
                    "closed",
                ],
                &["review_requested"],
            ),
            (Provider::Gitlab, Auth::GitlabToken | Auth::GitlabSigning) => (
                &[
                    "open",
                    "reopen",
                    "update",
                    "close",
                    "merge",
                    "approval",
                    "unapproval",
                    "approved",
                    "unapproved",
                ],
                &["open", "update"],
            ),
            _ => return Err("Authentification incompatible avec le fournisseur.".into()),
        };
        if self.actions.is_empty() || self.actions.iter().any(|a| !actions.contains(&a.as_str())) {
            return Err("Action non prise en charge.".into());
        }
        if self.reviewer_id.is_some_and(|id| {
            id == 0
                || self
                    .actions
                    .iter()
                    .any(|a| !reviewing.contains(&a.as_str()))
        }) {
            return Err(
                "reviewerId exige un ID positif et des actions d’attribution compatibles.".into(),
            );
        }
        if load_secrets {
            let value = std::env::var(&self.secret_env)
                .ok()
                .filter(|s| !s.is_empty())
                .ok_or("Secret absent.")?;
            self.secret = match self.auth {
                Auth::GitlabSigning => {
                    let encoded = value
                        .strip_prefix("whsec_")
                        .ok_or("Clé GitLab sans préfixe whsec_.")?;
                    let key = STANDARD
                        .decode(encoded)
                        .map_err(|_| "Clé GitLab base64 invalide.")?;
                    if key.len() < 32 {
                        return Err("Clé GitLab trop courte.".into());
                    }
                    key
                }
                _ => value.into_bytes(),
            };
        }
        Ok(())
    }

    pub fn accept(
        &self,
        name: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> std::result::Result<Option<(String, Value)>, StatusCode> {
        let delivery = self.authenticate(headers, body)?;
        let (event_header, event) = match self.provider {
            Provider::Github => ("x-github-event", "pull_request"),
            Provider::Gitlab => ("x-gitlab-event", "Merge Request Hook"),
        };
        if header(headers, event_header) != Some(event) {
            return Ok(None);
        }
        let raw: Value = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
        let (provider, repo, action, attrs, number_key, url_key, suffix) = match self.provider {
            Provider::Github => (
                "github",
                &raw["repository"]["full_name"],
                &raw["action"],
                &raw["pull_request"],
                "number",
                "html_url",
                "/pull/",
            ),
            Provider::Gitlab if raw["object_kind"] == "merge_request" => {
                let mr = &raw["object_attributes"];
                (
                    "gitlab",
                    &raw["project"]["path_with_namespace"],
                    &mr["action"],
                    mr,
                    "iid",
                    "url",
                    "/-/merge_requests/",
                )
            }
            Provider::Gitlab => return Ok(None),
        };
        let repo = repo.as_str().ok_or(StatusCode::BAD_REQUEST)?;
        let action = action.as_str().ok_or(StatusCode::BAD_REQUEST)?;
        let number = attrs[number_key]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(StatusCode::BAD_REQUEST)?;
        let source = attrs[url_key]
            .as_str()
            .and_then(raw_url)
            .ok_or(StatusCode::BAD_REQUEST)?;
        if !repo.eq_ignore_ascii_case(&self.repository)
            || !self.actions.contains(action)
            || !self.reviewer_matches(&raw, action)
        {
            return Ok(None);
        }
        let expected = format!(
            "{}/{}{suffix}{number}",
            self.instance.as_str().trim_end_matches('/'),
            self.repository
        );
        let canonical = Url::parse(&expected).map_err(|_| StatusCode::BAD_REQUEST)?;
        let path = source.path().trim_end_matches('/');
        let same_path = match self.provider {
            Provider::Github => path.eq_ignore_ascii_case(canonical.path()),
            Provider::Gitlab => path == canonical.path(),
        };
        if canonical.origin() != source.origin() || !same_path {
            return Ok(None);
        }
        let key = format!("webhook-{:x}", Sha256::digest(format!("{name}:{delivery}")));
        Ok(Some((
            key,
            json!({
                "provider":provider, "repository":self.repository, "action":action,
                "number":number, "url":expected,
            }),
        )))
    }

    fn authenticate(
        &self,
        headers: &HeaderMap,
        body: &[u8],
    ) -> std::result::Result<String, StatusCode> {
        let mac =
            || Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepte toute longueur");
        let unauthorized = StatusCode::UNAUTHORIZED;
        match self.auth {
            Auth::GithubHmac => {
                let signature = header(headers, "x-hub-signature-256").ok_or(unauthorized)?;
                let mut m = mac();
                m.update(body);
                let digest = format!("{:x}", m.finalize().into_bytes());
                let expected = format!("sha256={digest}");
                if !bool::from(expected.as_bytes().ct_eq(signature.as_bytes())) {
                    return Err(unauthorized);
                }
                header(headers, "x-github-delivery").ok_or(StatusCode::BAD_REQUEST)?;
                // The delivery header is not signed. Keep the existing key based on the signed body.
                Ok(digest)
            }
            Auth::GitlabToken => {
                let token = header(headers, "x-gitlab-token").ok_or(unauthorized)?;
                if !bool::from(self.secret.ct_eq(token.as_bytes())) {
                    return Err(unauthorized);
                }
                Ok(["idempotency-key", "webhook-id", "x-gitlab-event-uuid"]
                    .into_iter()
                    .find_map(|k| header(headers, k))
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{:x}", Sha256::digest(body))))
            }
            Auth::GitlabSigning => {
                let id = header(headers, "webhook-id").ok_or(unauthorized)?;
                let timestamp = header(headers, "webhook-timestamp").ok_or(unauthorized)?;
                let signed_at = timestamp.parse::<u64>().map_err(|_| unauthorized)?;
                if unix_time().abs_diff(signed_at) > 300 {
                    return Err(unauthorized);
                }
                let mut m = mac();
                m.update(format!("{id}.{timestamp}.").as_bytes());
                m.update(body);
                let sig = header(headers, "webhook-signature").ok_or(unauthorized)?;
                if !sig
                    .split_whitespace()
                    .filter_map(|s| s.strip_prefix("v1,"))
                    .filter_map(|s| STANDARD.decode(s).ok())
                    .any(|value| m.clone().verify_slice(&value).is_ok())
                {
                    return Err(unauthorized);
                }
                Ok(id.to_owned())
            }
        }
    }

    fn reviewer_matches(&self, payload: &Value, action: &str) -> bool {
        let Some(id) = self.reviewer_id else {
            return true;
        };
        let contains_id = |v: &Value| {
            v.as_array().is_some_and(|values| {
                values
                    .iter()
                    .any(|x| x.as_u64().or_else(|| x["id"].as_u64()) == Some(id))
            })
        };
        match self.provider {
            Provider::Github => {
                action == "review_requested"
                    && payload["requested_reviewer"]["id"].as_u64() == Some(id)
            }
            Provider::Gitlab if action == "open" => {
                contains_id(&payload["reviewers"])
                    || contains_id(&payload["object_attributes"]["reviewer_ids"])
            }
            Provider::Gitlab => {
                let change = &payload["changes"]["reviewer_ids"];
                let change = if change.is_null() || change.as_object().is_some_and(|m| m.is_empty())
                {
                    &payload["changes"]["reviewers"]
                } else {
                    change
                };
                contains_id(&change["current"]) && !contains_id(&change["previous"])
            }
        }
    }
}

pub fn header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let all = headers.get_all(key);
    let mut values = all.iter();
    let value = values.next()?.to_str().ok().filter(|s| !s.is_empty())?;
    values.next().is_none().then_some(value)
}
