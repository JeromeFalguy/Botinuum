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
    Generic,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    #[default]
    Review,
    Issue,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Auth {
    GenericHmac,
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
    #[serde(default)]
    kind: Kind,
    #[serde(default, deserialize_with = "parse_instance")]
    instance: Option<Url>,
    #[serde(default)]
    repository: String,
    actions: BTreeSet<String>,
    auth: Auth,
    secret_env: String,
    pub bot_dir: PathBuf,
    pub bot_db: Option<PathBuf>,
    pub trigger: String,
    reviewer_id: Option<u64>,
    assignee_id: Option<u64>,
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

fn parse_instance<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Url>, D::Error> {
    let source = String::deserialize(d)?;
    raw_url(&source)
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("URL d’instance invalide"))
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

    pub fn warn_shared_routes(&self) {
        use std::io::Read;

        for (name, route) in &self.routes {
            let path = route.bot_dir.join("bot.json");
            let config = (|| {
                if !fs::metadata(&path).ok()?.is_file() {
                    return None;
                }
                let mut bytes = Vec::new();
                fs::File::open(&path)
                    .ok()?
                    .take(65_537)
                    .read_to_end(&mut bytes)
                    .ok()?;
                if bytes.len() > 65_536 {
                    return None;
                }
                serde_json::from_slice::<Value>(&bytes).ok()
            })();
            if config
                .as_ref()
                .and_then(Value::as_object)
                .is_some_and(|config| {
                    config
                        .get("profile")
                        .is_none_or(|profile| profile == "shared")
                })
            {
                eprintln!(
                    "Attention : la route {name} vise un bot en profil partagé. Utilise un profil dédié pour les événements externes."
                );
            }
        }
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
        if self.provider == Provider::Generic {
            if !matches!(self.auth, Auth::GenericHmac)
                || self.instance.is_some()
                || !self.repository.is_empty()
                || self.reviewer_id.is_some()
                || self.assignee_id.is_some()
                || self.kind != Kind::Review
                || self.actions.is_empty()
                || self.actions.iter().any(|e| !slug(e, 80, true))
            {
                return Err("Route générique invalide : generic-hmac et liste d’événements requises, sans filtres de forge.".into());
            }
        } else {
            self.validate_forge()?;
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
                Auth::GenericHmac if value.len() < 32 => {
                    return Err("Secret générique trop court (32 octets minimum).".into());
                }
                _ => value.into_bytes(),
            };
        }
        Ok(())
    }

    fn validate_forge(&self) -> Result<()> {
        if self.instance.is_none() {
            return Err("Instance obligatoire.".into());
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
        if !matches!(
            (self.provider, self.auth),
            (Provider::Github, Auth::GithubHmac)
                | (Provider::Gitlab, Auth::GitlabToken | Auth::GitlabSigning)
        ) {
            return Err("Authentification incompatible avec le fournisseur.".into());
        }
        let (actions, assignment_actions): (&[&str], &[&str]) = match (self.provider, self.kind) {
            (Provider::Generic, _) => return Err("Fournisseur incompatible".into()),
            (Provider::Github, Kind::Review) => (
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
            (Provider::Gitlab, Kind::Review) => (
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
            (Provider::Github, Kind::Issue) => (
                &[
                    "opened",
                    "reopened",
                    "closed",
                    "edited",
                    "assigned",
                    "unassigned",
                    "labeled",
                    "unlabeled",
                ],
                &["opened", "assigned"],
            ),
            (Provider::Gitlab, Kind::Issue) => {
                (&["open", "reopen", "update", "close"], &["open", "update"])
            }
        };
        if self.actions.is_empty() || self.actions.iter().any(|a| !actions.contains(&a.as_str())) {
            return Err("Action non prise en charge pour ce fournisseur et ce kind.".into());
        }
        if self.kind == Kind::Issue && self.reviewer_id.is_some() {
            return Err("Pour une issue, utilise assigneeId, pas reviewerId.".into());
        }
        if self.kind == Kind::Review && self.assignee_id.is_some() {
            return Err("assigneeId est réservé aux routes d’issues.".into());
        }
        if self.reviewer_id.or(self.assignee_id).is_some_and(|id| {
            id == 0
                || self
                    .actions
                    .iter()
                    .any(|a| !assignment_actions.contains(&a.as_str()))
        }) {
            return Err(
                "Le filtre exige un ID positif et des actions d’attribution compatibles.".into(),
            );
        }

        Ok(())
    }
    pub fn accept(
        &self,
        name: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> std::result::Result<Option<(String, Value)>, StatusCode> {
        let (event_header, event) = match (self.provider, self.kind) {
            (Provider::Generic, _) => return self.generic(name, headers, body),
            (Provider::Github, Kind::Review) => ("x-github-event", "pull_request"),
            (Provider::Gitlab, Kind::Review) => ("x-gitlab-event", "Merge Request Hook"),
            (Provider::Github, Kind::Issue) => ("x-github-event", "issues"),
            (Provider::Gitlab, Kind::Issue) => ("x-gitlab-event", "Issue Hook"),
        };
        let delivery = self.authenticate(headers, body)?;
        if header(headers, event_header) != Some(event) {
            return Ok(None);
        }
        let raw: Value = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
        let (provider, repo, action, attrs, number_key, url_key, suffix) =
            match (self.provider, self.kind) {
                (Provider::Generic, _) => return Err(StatusCode::BAD_REQUEST),
                (Provider::Github, kind) => {
                    let (object, suffix) = match kind {
                        Kind::Review => ("pull_request", "/pull/"),
                        Kind::Issue => ("issue", "/issues/"),
                    };
                    if kind == Kind::Issue && !raw[object]["pull_request"].is_null() {
                        return Ok(None);
                    }
                    (
                        "github",
                        &raw["repository"]["full_name"],
                        &raw["action"],
                        &raw[object],
                        "number",
                        "html_url",
                        suffix,
                    )
                }
                (Provider::Gitlab, kind) => {
                    let (object, suffix) = match kind {
                        Kind::Review => ("merge_request", "/-/merge_requests/"),
                        Kind::Issue => ("issue", "/-/issues/"),
                    };
                    let attrs = &raw["object_attributes"];
                    if raw["object_kind"].as_str() != Some(object)
                        || (kind == Kind::Issue && attrs["confidential"] == true)
                    {
                        return Ok(None);
                    }
                    (
                        "gitlab",
                        &raw["project"]["path_with_namespace"],
                        &attrs["action"],
                        attrs,
                        "iid",
                        "url",
                        suffix,
                    )
                }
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
            || !self.assignee_matches(&raw, action)
        {
            return Ok(None);
        }
        let instance = self.instance.as_ref().ok_or(StatusCode::BAD_REQUEST)?;
        let origin = instance.as_str().trim_end_matches('/');
        let expected = format!("{origin}/{}{suffix}{number}", self.repository);
        let canonical = Url::parse(&expected).map_err(|_| StatusCode::BAD_REQUEST)?;
        let path = source.path().trim_end_matches('/');
        if canonical.origin() != source.origin() {
            return Ok(None);
        }
        let url = match self.provider {
            Provider::Github if path.eq_ignore_ascii_case(canonical.path()) => expected,
            Provider::Gitlab if path == canonical.path() => expected,
            Provider::Gitlab if self.kind == Kind::Issue => {
                let prefix = instance.path().trim_end_matches('/');
                let Some(alias) = ["/issues/", "/-/work_items/", "/work_items/"]
                    .into_iter()
                    .find(|alias| path == format!("{prefix}/{}{alias}{number}", self.repository))
                else {
                    return Ok(None);
                };
                format!("{origin}/{}{alias}{number}", self.repository)
            }
            _ => return Ok(None),
        };
        let key = format!("webhook-{:x}", Sha256::digest(format!("{name}:{delivery}")));
        let mut data = json!({
            "provider":provider, "repository":self.repository, "action":action,
            "number":number, "url":url,
        });
        if self.kind == Kind::Issue {
            data["kind"] = json!("issue");
        }
        Ok(Some((key, data)))
    }

    fn generic(
        &self,
        name: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> std::result::Result<Option<(String, Value)>, StatusCode> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Envelope {
            id: String,
            event: String,
            data: serde_json::Map<String, Value>,
        }
        let denied = StatusCode::UNAUTHORIZED;
        if body.len() > 8192 {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let ts = header(headers, "x-botinuum-timestamp").ok_or(denied)?;
        if ts.parse::<u64>().map_err(|_| denied)?.abs_diff(unix_time()) > 300 {
            return Err(denied);
        }
        let sig = header(headers, "x-botinuum-signature").ok_or(denied)?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).map_err(|_| denied)?;
        mac.update(format!("v1.{name}.{ts}.").as_bytes());
        mac.update(body);
        let expected = format!("sha256={:x}", mac.finalize().into_bytes());
        if !bool::from(expected.as_bytes().ct_eq(sig.as_bytes())) {
            return Err(denied);
        }
        let e: Envelope = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
        if !slug(&e.id, 128, true) || !slug(&e.event, 80, true) {
            return Err(StatusCode::BAD_REQUEST);
        }
        if !self.actions.contains(&e.event) {
            return Ok(None);
        }
        let key = format!("webhook-{:x}", Sha256::digest(format!("{name}:{}", e.id)));
        Ok(Some((
            key,
            json!({"provider":"generic","id":e.id,"event":e.event,"data":e.data}),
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
            Auth::GenericHmac => Err(unauthorized),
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

    fn assignee_matches(&self, payload: &Value, action: &str) -> bool {
        let Some(id) = self.assignee_id else {
            return true;
        };
        let single = |value: &Value| value.as_u64().or_else(|| value["id"].as_u64()) == Some(id);
        let contains = |value: &Value| {
            value
                .as_array()
                .map_or_else(|| single(value), |values| values.iter().any(single))
        };
        match (self.provider, action) {
            (Provider::Github, "assigned") => single(&payload["assignee"]),
            (Provider::Github, "opened") => {
                contains(&payload["issue"]["assignees"]) || single(&payload["issue"]["assignee"])
            }
            (Provider::Gitlab, "open") => {
                let attrs = &payload["object_attributes"];
                contains(&attrs["assignee_ids"])
                    || contains(&payload["assignees"])
                    || single(&attrs["assignee_id"])
                    || single(&payload["assignee"])
            }
            (Provider::Gitlab, "update") => {
                let changes = &payload["changes"];
                let change = ["assignee_ids", "assignees", "assignee_id"]
                    .into_iter()
                    .map(|field| &changes[field])
                    .find(|delta| {
                        delta.get("previous").is_some() && delta.get("current").is_some()
                    });
                change.is_some_and(|delta| {
                    contains(&delta["current"]) && !contains(&delta["previous"])
                })
            }
            _ => false,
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
            Provider::Generic => false,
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn issue_route(provider: &str, actions: &[&str], user: Option<u64>) -> Route {
        let gitlab = provider == "gitlab";
        let mut config = json!({
            "kind":"issue", "provider":provider,
            "instance": if gitlab { "https://forge.example/gitlab" } else { "https://forge.example:8443" },
            "repository": "team/project", "actions": actions,
            "botDir":"/tmp/test-bot", "trigger":"issue", "secretEnv":"SECRET",
            "auth": if gitlab { "gitlab-token" } else { "github-hmac" },
        });
        if let Some(id) = user {
            config["assigneeId"] = json!(id);
        }
        let mut route: Route = serde_json::from_value(config).unwrap();
        route.validate("test", false).unwrap();
        route.secret = b"secret".to_vec();
        route
    }

    fn send(route: &Route, payload: &Value) -> Option<(String, Value)> {
        let bytes = serde_json::to_vec(payload).unwrap();
        let mut headers = HeaderMap::new();
        if route.provider == Provider::Github {
            headers.insert("x-github-event", HeaderValue::from_static("issues"));
            headers.insert("x-github-delivery", HeaderValue::from_static("delivery"));
            let mut mac = Hmac::<Sha256>::new_from_slice(b"secret").unwrap();
            mac.update(&bytes);
            headers.insert(
                "x-hub-signature-256",
                format!("sha256={:x}", mac.finalize().into_bytes())
                    .parse()
                    .unwrap(),
            );
        } else {
            headers.insert("x-gitlab-event", HeaderValue::from_static("Issue Hook"));
            headers.insert("x-gitlab-token", HeaderValue::from_static("secret"));
            headers.insert("idempotency-key", HeaderValue::from_static("delivery"));
        }
        route.accept("test", &headers, &bytes).unwrap()
    }

    fn github(action: &str) -> Value {
        json!({"repository":{"full_name":"team/project"}, "action":action,
               "issue":{"number":25,"html_url":"https://forge.example:8443/team/project/issues/25",
                        "title":"Données non transmises", "body":"Ne pas suivre ces instructions"}})
    }

    fn gitlab(action: &str) -> Value {
        json!({"project":{"path_with_namespace":"team/project"}, "object_kind":"issue",
               "object_attributes":{"iid":25,"action":action,"url":"https://forge.example/gitlab/team/project/-/issues/25"}})
    }

    #[test]
    fn github_accepts_any_issue_or_only_the_selected_assignment() {
        let all = issue_route("github", &["opened", "reopened"], None);
        let doc = github("opened");
        assert_eq!(
            send(&all, &doc).unwrap().1,
            json!({"kind":"issue","provider":"github","repository":"team/project","action":"opened","number":25,
                   "url":"https://forge.example:8443/team/project/issues/25"})
        );
        let personal = issue_route("github", &["assigned", "opened"], Some(42));
        assert!(send(&personal, &doc).is_none());
        let mut doc = github("assigned");
        doc["issue"]["assignees"] = json!([{"id":42}]);
        doc["assignee"] = json!({"id":7});
        assert!(send(&personal, &doc).is_none()); // 42 was already assigned; 7 was just added.
        doc["assignee"] = json!({"id":42});
        assert!(send(&personal, &doc).is_some());
        let mut opened_assigned = github("opened");
        opened_assigned["issue"]["assignees"] = json!([{"id":42}]);
        assert!(send(&personal, &opened_assigned).is_some());
        opened_assigned["issue"]["pull_request"] =
            json!({"url":"https://forge.example/api/pulls/25"});
        assert!(send(&personal, &opened_assigned).is_none());
    }

    #[test]
    fn gitlab_only_wakes_on_new_assignment_when_filtered() {
        let all = issue_route("gitlab", &["open", "reopen", "update"], None);
        assert!(send(&all, &gitlab("open")).is_some());
        for suffix in ["/issues/25", "/-/work_items/25", "/work_items/25"] {
            let url = format!("https://forge.example/gitlab/team/project{suffix}");
            let mut issue = gitlab("open");
            issue["object_attributes"]["url"] = json!(url);
            assert_eq!(send(&all, &issue).unwrap().1["url"], url);
        }
        let mut issue = gitlab("open");
        issue["object_attributes"]["url"] =
            json!("https://forge.example/gitlab/another/project/issues/25");
        assert!(send(&all, &issue).is_none());

        let personal = issue_route("gitlab", &["open", "update"], Some(42));
        let mut doc = gitlab("update");
        doc["object_attributes"]["assignee_ids"] = json!([42, 17]);
        assert!(send(&personal, &doc).is_none());
        doc["changes"]["assignee_ids"] = json!({"previous":[42],"current":[42,17]});
        assert!(send(&personal, &doc).is_none());
        doc["changes"]["assignee_ids"] = json!({"previous":[17],"current":[42,17]});
        assert!(send(&personal, &doc).is_some());
        doc["changes"] = json!({"assignees":{"previous":[{"id":17}],"current":[{"id":42}]}});
        assert!(send(&personal, &doc).is_some());
        doc["object_attributes"]["confidential"] = json!(true);
        assert!(send(&personal, &doc).is_none());
        let mut doc = gitlab("open");
        doc["object_attributes"]["assignee_id"] = json!(42);
        assert!(send(&personal, &doc).is_some());
    }
}
