#[cfg(test)]
mod tests {
    use hub_app::{desktop_tasks::request, topics::FileTopics};
    use hub_core::{
        domain::BackendKind,
        tasks::{TaskStatus, service::TaskService},
    };
    use hub_telegram::hub::tasks::Request;

    fn ts() -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_700_000_000).unwrap()
    }
    #[test]
    fn parent_project_queues_agent_selected_worktrees_and_honors_manual_binding() {
        use hub_telegram::hub::tasks::parse;
        use std::{fs, path::Path};

        let project = tempfile::tempdir().unwrap();
        let canonical = hub_telegram::paths::workspace_root(project.path()).unwrap();
        let root = canonical.as_path();
        for repo in ["api", "web client"] {
            fs::create_dir_all(root.join(repo).join(".git")).unwrap();
        }
        let service = TaskService::new(Box::new(FileTopics::new(root.join("topics.json"))));
        let command = |text| request(&service, root, BackendKind::Qwen, parse(text)?, None, root);
        let created = command("create Login | Почини вход").unwrap().tasks.remove(0);
        assert!(created.repository.is_none());
        assert!(service.pending(true).is_none());
        assert!(command("repository 1 1 ../other").is_err());
        let selected = command("repository 1 1 web client").unwrap().tasks.remove(0);
        assert_eq!(selected.repository.as_deref(), Some(Path::new("web client")));
        assert!(command("worktree 1 1").is_err());
        let queued = command("worktree 1 2").unwrap().tasks.remove(0);
        assert_eq!(service.pending(true).unwrap().workspace_project, root.join("web client"));
        assert_eq!(queued.workspace_project(), root.join("web client"));
        assert_eq!(queued.project, root);

        let named = command("create Bug | Исправь api/src/lib.rs").unwrap().tasks.remove(0);
        assert!(named.repository.is_none());
        let queued = command("worktree 2 1").unwrap().tasks.remove(0);
        assert!(queued.agent_worktrees);
        assert!(queued.repository.is_none());
        assert_eq!(queued.execution_dir(), root.join(".agent-hub-worktrees/2"));
        assert!(
            service
                .pending_entries(true)
                .iter()
                .any(|entry| entry.id == 2 && entry.agent_worktrees)
        );
        assert!(command("repository 2 3 .").is_err());

        let mut rules = service.read().unwrap().rules(root);
        rules.isolate_new_tasks = true;
        request(
            &service,
            root,
            BackendKind::Qwen,
            Request::SaveProjectRules { revision: 0, rules },
            None,
            root,
        )
        .unwrap();
        let isolated = command("create Bug | Почини web client").unwrap().tasks.remove(0);
        assert!(isolated.agent_worktrees);
        assert!(isolated.repository.is_none());
        assert!(isolated.selected_worktree());
        let reset = command("repository 3 2 .").unwrap().tasks.remove(0);
        assert!(reset.repository.is_none());
        assert!(!reset.agent_worktrees);
        let agent = command("repositories 3 3").unwrap().tasks.remove(0);
        assert!(agent.agent_worktrees);
        assert!(command("repositories 3 3").is_err());
        let pinned = command("repository 3 4 api").unwrap().tasks.remove(0);
        assert!(!pinned.agent_worktrees);
        assert_eq!(pinned.repository.as_deref(), Some(Path::new("api")));
        fs::remove_dir_all(root.join("web client")).unwrap();
        let single = command("create Last | Один проект").unwrap().tasks.remove(0);
        assert!(!single.agent_worktrees);
        assert_eq!(single.repository.as_deref(), Some(Path::new("api")));
    }
    #[test]
    fn local_management_is_persistent_revisioned_and_project_scoped() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let other = root.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let file = root.path().join("topics.json");
        let service = TaskService::new(Box::new(FileTopics::new(file.clone())));
        let apply = |project: &std::path::Path, op| {
            request(&service, project, BackendKind::Qwen, op, root.path().to_str(), root.path())
        };
        let snapshot =
            apply(&project, Request::Create { title: "Local".into(), prompt: "Inspect".into() })
                .unwrap();
        let id = snapshot.tasks[0].id;
        apply(&project, Request::Status { id, revision: 1, status: TaskStatus::Deferred }).unwrap();
        assert!(
            apply(&project, Request::Assign { id, revision: 1, backend: BackendKind::Codex })
                .is_err()
        );
        assert!(apply(&other, Request::Get(id)).is_err());
        assert!(apply(&other, Request::List).unwrap().tasks.is_empty());
        apply(
            &project,
            Request::SaveRules {
                revision: 0, enabled: true, text: "Русский язык".into()
            },
        )
        .unwrap();
        drop(service);
        let restored = TaskService::new(Box::new(FileTopics::new(file)));
        let snapshot =
            request(&restored, &project, BackendKind::Qwen, Request::List, None, root.path())
                .unwrap();
        assert_eq!(snapshot.tasks[0].status, TaskStatus::Deferred);
        assert_eq!(snapshot.rules.text, "Русский язык");
        assert!(snapshot.tasks[0].runs.is_empty());
    }
    #[test]
    fn delete_checks_scope_revision_activity_and_removes_only_delivered_copy() {
        use hub_core::tasks::{ResultFile, RunState, service::Access};
        use hub_telegram::hub::tasks::parse;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let topics = data.path().join("topics.json");
        let service = TaskService::new(Box::new(FileTopics::new(topics.clone())));
        let apply = |path, op| request(&service, path, BackendKind::Qwen, op, None, project.path());
        let id = apply(
            project.path(),
            Request::Create { title: "Report".into(), prompt: "Inspect".into() },
        )
        .unwrap()
        .tasks[0]
            .id;
        let delete = |revision| Request::Delete { id, revision };
        assert!(parse("delete 1 1").is_err());
        assert!(parse("delete 1 1 confirm").is_ok());
        assert!(apply(data.path(), delete(1)).is_err());
        assert!(apply(project.path(), delete(2)).is_err());
        let key = "aa".repeat(16);
        let name = "report.txt";
        let dir = data.path().join("task-files").join(&key);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), "copy").unwrap();
        std::fs::write(project.path().join(name), "original").unwrap();
        service
            .access(Access::Internal, |book, _| {
                book.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default())?;
                book.record_file(
                    id,
                    1,
                    ResultFile { key, name: name.into(), caption: String::new(), bytes: 4 },
                )
            })
            .unwrap();
        assert!(apply(project.path(), delete(2)).is_err());
        service
            .access(Access::Internal, |book, _| book.finish(id, 1, RunState::Completed, ts()))
            .unwrap();
        service
            .access(Access::Internal, |book, _| {
                book.enqueue(id, 3, Some("More".into()), false, None)
            })
            .unwrap();
        assert!(apply(project.path(), delete(4)).is_err());
        apply(project.path(), Request::Unqueue { id, revision: 4 }).unwrap();
        apply(project.path(), delete(5)).unwrap();
        assert!(!dir.exists());
        assert!(project.path().join(name).is_file());
        let restored = TaskService::new(Box::new(FileTopics::new(topics)));
        assert!(restored.read().unwrap().get(id).is_err());
        assert!(
            restored
                .access(Access::Edit, |book, _| book.create(
                    project.path().into(),
                    "qwen",
                    "Another",
                    "Inspect"
                ))
                .unwrap()
                > id
        );
    }
    #[test]
    fn configured_root_is_enforced_even_without_telegram_credentials() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let service = TaskService::new(Box::new(FileTopics::new(root.path().join("topics.json"))));
        assert!(
            request(
                &service,
                outside.path(),
                BackendKind::Qwen,
                Request::Create { title: "No".into(), prompt: "Read".into() },
                root.path().to_str(),
                root.path()
            )
            .is_err()
        );
        assert!(service.read().unwrap().tasks().is_empty());
    }
    #[test]
    fn attention_lists_failed_and_review_tasks_across_projects_and_obeys_root() {
        use hub_app::desktop_tasks::{Attention, index};
        use hub_core::tasks::{RunState, service::Access};
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("one");
        let second = root.path().join("two");
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&second).unwrap();
        let service = TaskService::new(Box::new(FileTopics::new(root.path().join("topics.json"))));
        let projects = [&project, &second, &outside.path().to_path_buf()];
        for (n, path) in projects.iter().enumerate() {
            let t = request(
                &service,
                path,
                BackendKind::Codex,
                Request::Create { title: format!("task {n}"), prompt: "read".into() },
                None,
                root.path(),
            )
            .unwrap();
            let id = t.tasks[0].id;
            service
                .access(Access::Internal, |b, _| {
                    let run =
                        b.begin(id, 1, None, ts(), &hub_core::settings::AgentRoles::default())?;
                    if n == 0 {
                        b.unavailable(id, run, "Нет подключения к исполнителю")?;
                    } else {
                        b.record(id, run, "Черновики сохраняются для каждой задачи.")?;
                    }
                    b.finish(
                        id,
                        run,
                        if n == 0 { RunState::Failed } else { RunState::Completed },
                        ts(),
                    )
                })
                .unwrap();
        }
        let rows = index(&service, root.path().to_str(), root.path()).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].reason, Some(Attention::AgentFailed));
        assert_eq!(rows[1].reason, Some(Attention::Review));
        assert_eq!(rows[0].summary, "Нет подключения к исполнителю");
        assert_eq!(rows[1].summary, "Черновики сохраняются для каждой задачи.");
        assert_eq!(rows[1].backend, "codex");
        let id = rows[1].id;
        service
            .access(Access::Edit, |b, _| {
                b.set_status(id, b.get(id)?.revision, TaskStatus::Accepted)
            })
            .unwrap();
        assert!(index(&service, root.path().to_str(), root.path()).unwrap()[1].reason.is_none());
    }

    #[test]
    fn project_with_only_archived_tasks_remains_searchable_without_an_inbox_item() {
        use hub_app::desktop_tasks::index;
        use hub_core::tasks::service::Access;
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("archive");
        std::fs::create_dir(&project).unwrap();
        let service = TaskService::new(Box::new(FileTopics::new(root.path().join("topics.json"))));
        let prompt = "Сводка по НОЧНОЙ смене";
        let created = request(
            &service,
            &project,
            BackendKind::Codex,
            Request::Create { title: "Сводка".into(), prompt: prompt.into() },
            None,
            root.path(),
        )
        .unwrap();
        let id = created.tasks[0].id;
        service
            .access(Access::Edit, |book, _| {
                book.set_status(id, 1, TaskStatus::NeedsReview)?;
                book.set_archived(id, book.get(id)?.revision, true)
            })
            .unwrap();
        let rows = index(&service, root.path().to_str(), root.path()).unwrap();
        assert!(
            matches!(rows.as_slice(), [row] if row.id == id && row.archived && row.status == TaskStatus::NeedsReview
            && row.prompt.as_ref() == prompt && row.reason.is_none() && row.summary.is_empty())
        );
    }
}
