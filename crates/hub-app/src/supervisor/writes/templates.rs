use super::{
    Answer, Call, Connector, Kind, Path, ProjectRules, Result, Selection, Supervisor, TaskBook,
    Value, json, operation_digest, parse, review, scope_key, wire,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs};
use wire::g06::{Delete, SCENARIOS, Save, Template, TemplatePreview, Version};

#[derive(Default, Serialize, Deserialize)]
struct Store {
    items: BTreeMap<String, Version>,
    receipts: BTreeMap<String, (String, Value)>,
}

fn valid(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

pub(super) fn directory() -> Result<std::path::PathBuf> {
    Ok(crate::dirs::AppDirs::locate()
        .ok_or(Kind::Unavailable)?
        .topics()
        .with_file_name("templates-v1"))
}
impl Store {
    fn open(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| Kind::Unavailable),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err(Kind::Unavailable),
        }
    }
    fn persist(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut f, self)?;
        f.as_file().sync_all()?;
        let saved = f.persist(path)?;
        super::review_files::sync_saved(dir, &saved)
    }
    fn revision(&self, id: &str, expected: u64) -> Result<()> {
        if !valid(id) {
            return Err(Kind::Unsupported);
        }
        if self.items.get(id).map_or(0, |v| v.revision.0) != expected {
            return Err(Kind::StaleRevision);
        }
        Ok(())
    }
    fn change(&mut self, id: String, rev: u64, template: Option<Template>) -> Result<u64> {
        self.revision(&id, rev)?;
        if SCENARIOS.contains(&id.as_str()) {
            return Err(Kind::AccessDenied);
        }
        if template.is_none() && self.items.get(&id).is_none_or(|v| v.template.is_none()) {
            return Err(Kind::StaleRevision);
        }
        if self.items.len() >= 64 && !self.items.contains_key(&id) || self.receipts.len() >= 4096 {
            return Err(Kind::LimitExceeded);
        }
        let next = rev.checked_add(1).ok_or(Kind::LimitExceeded)?;
        self.items.insert(
            id.clone(),
            Version { template_id: id, revision: wire::Counter(next), template, builtin: false },
        );
        Ok(next)
    }
}
fn builtins(git: bool) -> impl Iterator<Item = Version> {
    SCENARIOS
        .into_iter()
        .zip([
            "Add regression tests",
            "Review changes",
            "Evaluate architecture",
            "Review dependency updates",
            "Investigate performance",
            "Update documentation",
            "Review CI failures",
        ])
        .map(move |(id, text)| Version {
            template_id: id.into(),
            revision: wire::Counter(0),
            builtin: true,
            template: Some(Template {
                template_id: id.into(),
                title: text.into(),
                instruction: text.into(),
                backend: "codex".into(),
                options: wire::TaskOptions { model: None, mode: None, effort: None },
                git_mode: if git { "isolated" } else { "workspace" }.into(),
                verification: false,
                reviewer: None,
            }),
        })
}
impl<C: Connector> Supervisor<C> {
    fn template_execution(
        &self,
        t: &Template,
        root: &Path,
        rules: &ProjectRules,
        revision: u64,
    ) -> Result<Value> {
        if revision != rules.revision {
            return Err(Kind::StaleRules);
        }
        if rules.isolate_new_tasks
            || t.title.trim().is_empty()
            || t.title.len() > 120
            || t.instruction.trim().is_empty()
            || t.instruction.len() > 8192
            || t.options.mode.is_some()
            || t.options.effort.is_some()
            || !matches!(
                (t.git_mode.as_str(), rules.git.is_some()),
                ("workspace", false) | ("shared" | "isolated", true)
            )
        {
            return Err(Kind::Unsupported);
        }
        if let Some(agent) = &t.reviewer {
            Selection::project(&self.state, agent, root)?;
        }
        let s = Selection::project(&self.state, &t.backend, root)?;
        if t.options.model.is_some() && t.options.model != s.model {
            return Err(Kind::StaleRules);
        }
        if t.verification && rules.workflow.is_none() {
            return Err(Kind::StaleRules);
        }
        let checks = rules
            .workflow
            .iter()
            .map(hub_core::tasks::workflow::WorkflowChoice::command)
            .collect::<Vec<_>>();
        Ok(
            json!({"workspace":t.git_mode,"source_writable":t.git_mode!="isolated","agent":t.backend,"cli":s.path,"effective":s.effective(t.git_mode!="isolated",t.git_mode!="isolated"),"mode":s.mode,"effort":s.effort,"model":s.model,"policy":"configured","approval":"provider","network":t.git_mode!="isolated","checks":checks}),
        )
    }
    pub(super) fn templates(&self, call: &Call, book: &TaskBook, physical: &str) -> Result<Answer> {
        let root = self.request_root(call);
        let path = directory()?.join(format!("{physical}.json"));
        let mut store = Store::open(&path)?;
        let project = &call.scope.project_id;
        let rules = book.rules(&root);
        let p = &call.params;
        let method = call.method.as_str();
        match method {
            "templates.receipt" => {
                let query: wire::g06::TemplateReceipt = parse(p)?;
                project.check(&query.project_id)?;
                let (_, value) = store
                    .receipts
                    .get(&query.operation_id.0.to_string())
                    .ok_or(Kind::OutcomeUnknown)?;
                let mut receipt: wire::g06::Change = parse(value)?;
                receipt.project_id = project.clone();
                wire::Method::check(&query, &receipt)?;
                return review::bounded(json!(receipt));
            }
            "templates.list" => {
                let items = builtins(rules.git.is_some())
                    .chain(store.items.into_values())
                    .collect::<Vec<_>>();
                return review::bounded(json!({"project_id":project,"items":items}));
            }
            "templates.preview" => {
                let q: TemplatePreview = parse(p)?;
                store.revision(&q.template.template_id, q.expected_revision.0)?;
                let execution =
                    self.template_execution(&q.template, &root, &rules, q.rules_revision.0)?;
                let prompt = if rules.enabled {
                    format!("{}\n\n{}", rules.text, q.template.instruction)
                } else {
                    q.template.instruction.clone()
                };
                return review::bounded(
                    json!({"project_id":project,"template":q.template,"execution":execution,"prompt":prompt,"revision":q.expected_revision,"rules_revision":q.rules_revision}),
                );
            }
            _ => {}
        }
        let op: wire::OperationGet = parse(p)?;
        let uuid = op.operation_id.0.to_string();
        let digest = operation_digest(method, p)?;
        if book.operation(physical, &uuid).is_some() {
            return Err(Kind::OperationConflict);
        }
        if let Some((old, r)) = store.receipts.get(&uuid) {
            if old != &digest {
                return Err(Kind::OperationConflict);
            }
            let mut r = r.clone();
            r.as_object_mut().ok_or(Kind::Unavailable)?.insert("project_id".into(), json!(project));
            return review::bounded(r);
        }
        if !self.isolated {
            crate::automation::ipc::check_unused(physical, &op.operation_id)?;
        }
        let (id, expected, t) = match method {
            "templates.save" => {
                let q: Save = parse(p)?;
                self.template_execution(&q.template, &root, &rules, q.rules_revision.0)?;
                (q.template.template_id.clone(), q.expected_revision.0, Some(q.template))
            }
            "templates.delete" => {
                let q: Delete = parse(p)?;
                (q.template_id, q.expected_revision.0, None)
            }
            _ => return Err(Kind::Unsupported),
        };
        let deleted = t.is_none();
        let next = store.change(id.clone(), expected, t)?;
        review::bounded(
            json!({"project_id":project,"items":builtins(rules.git.is_some()).chain(store.items.values().cloned()).collect::<Vec<_>>()}),
        )?;
        let reply = json!({"project_id":project,"operation_id":op.operation_id,"template_id":id,"revision":wire::Counter(next),"deleted":deleted});
        store.receipts.insert(uuid, (digest, reply.clone()));
        (call.check)()?;
        if scope_key(&root)? != physical {
            return Err(Kind::WrongProject);
        }
        store.persist(&path).map_err(|_| Kind::OutcomeUnknown)?;
        review::bounded(reply)
    }
}
#[test]
fn template_revision_conflict() {
    let mut store = Store::default();
    let t = builtins(false).next().unwrap().template;
    let id = String::from("custom");
    assert_eq!(store.change(id.clone(), 0, t.clone()), Ok(1));
    assert_eq!(store.change(id.clone(), 1, None), Ok(2));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    store.persist(&path).unwrap();
    let mut store = Store::open(&path).unwrap();
    for rev in [0, 1] {
        assert_eq!(store.change(id.clone(), rev, t.clone()), Err(Kind::StaleRevision));
    }
    assert_eq!(store.change(id, 2, t), Ok(3));
}

pub(super) fn check_unused(home: &Path, physical: &str, id: &str) -> Result<()> {
    let path = home.to_owned().join(format!("{physical}.json"));
    if Store::open(&path)?.receipts.contains_key(id) {
        return Err(Kind::OperationConflict);
    }
    Ok(())
}

#[test]
fn template_uuid_reserved_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::default();
    for method in ["templates.save", "templates.delete"] {
        let id = uuid::Uuid::new_v4().to_string();
        store.receipts.insert(id.clone(), (method.into(), json!({})));
        store.persist(&root.path().join("p.json")).unwrap();
        assert_eq!(check_unused(root.path(), "p", &id), Err(Kind::OperationConflict));
        assert_eq!(check_unused(root.path(), "other", &id), Ok(()));
    }
}
