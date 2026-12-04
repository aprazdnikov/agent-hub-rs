use std::collections::HashSet;
use std::hash::Hash;

use super::{
    Capability, Description, ErrorKind, Event, Finding, PluginError, Position, Reply, Request,
    Subscription,
};

fn unique<T: Eq + Hash>(items: &[T]) -> bool {
    let mut seen = HashSet::new();
    items.iter().all(|item| seen.insert(item))
}

fn single(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

fn optional_line(value: Option<&str>, limit: usize) -> bool {
    value.is_none_or(|value| single(value, limit))
}

fn text(value: &str, limit: usize) -> bool {
    value.len() <= limit
        && !value.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
}

fn link(value: &str) -> bool {
    single(value, 4096)
        && reqwest::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

fn check(condition: bool, message: &str) -> Result<(), PluginError> {
    if condition { Ok(()) } else { Err(PluginError::invalid(message)) }
}

impl Description {
    pub fn validate(&self) -> Result<(), PluginError> {
        check(identifier(&self.id) && single(&self.name, 256), "Некорректное имя или ID плагина.")?;
        check(
            !self.event_kinds.is_empty()
                && self.event_kinds.len() <= 64
                && self.event_kinds.iter().all(|kind| identifier(kind))
                && unique(&self.event_kinds),
            "Проверьте список типов событий плагина.",
        )?;
        check(
            unique(&self.capabilities)
                && [Capability::Poll, Capability::Inspect]
                    .iter()
                    .all(|cap| self.capabilities.contains(cap)),
            "Плагину нужны возможности poll и inspect.",
        )?;
        check(
            unique(&self.publish_kinds)
                && self.publish_kinds.iter().all(|k| self.event_kinds.contains(k))
                && self.capabilities.contains(&Capability::PublishIdempotent)
                    != self.publish_kinds.is_empty(),
            "Для публикуемых событий нужна возможность publish_idempotent.",
        )
    }
}

impl Subscription {
    pub fn validate(&self, description: &Description) -> Result<(), PluginError> {
        check(
            single(&self.repository, 2048)
                && self.branches.len() <= 128
                && self.branches.iter().all(|b| single(b, 1024)),
            "Некорректная подписка или список веток.",
        )?;
        if description.event_kinds.contains(&self.event_kind) {
            Ok(())
        } else {
            Err(PluginError::new(
                ErrorKind::Unsupported,
                "Плагин не поддерживает выбранный тип событий.",
            ))
        }
    }
}

impl Event {
    fn validate(&self) -> Result<(), PluginError> {
        check(
            single(&self.id, 256)
                && single(&self.version, 256)
                && single(&self.title, 4096)
                && (self.url.is_empty() || link(&self.url))
                && optional_line(self.source_branch.as_deref(), 1024)
                && optional_line(self.target_branch.as_deref(), 1024),
            "Некорректные данные события плагина.",
        )
    }
}

impl Position {
    fn valid(&self) -> bool {
        let path = |value: &str| {
            single(value, 4096)
                && !value.contains(['\\', ':'])
                && value.split('/').all(|c| !matches!(c, "" | "." | ".."))
        };
        path(&self.old_path)
            && path(&self.new_path)
            && (self.old_line.is_some() || self.new_line.is_some())
            && self.old_line != Some(0)
            && self.new_line != Some(0)
    }
}

impl Finding {
    pub(crate) fn valid_body(body: &str) -> bool {
        !body.trim().is_empty() && text(body, 16 * 1024)
    }

    pub fn validate(&self) -> Result<(), PluginError> {
        check(
            Self::valid_body(&self.body) && self.position.as_ref().is_none_or(Position::valid),
            "Некорректное замечание или позиция в изменениях.",
        )
    }
}

impl Request {
    pub fn validate(&self, description: &Description) -> Result<(), PluginError> {
        match self {
            Self::Describe => Ok(()),
            Self::ReadContext { subscription } => {
                if !description.capabilities.contains(&Capability::ReadContext) {
                    return Err(PluginError::new(
                        ErrorKind::Unsupported,
                        "Плагин не предоставляет контекст подключения.",
                    ));
                }
                subscription.validate(description)
            }
            Self::Poll { subscription, cursor } => {
                subscription.validate(description)?;
                check(optional_line(cursor.as_deref(), 4096), "Некорректный курсор подписки.")
            }
            Self::Inspect { subscription, event } => {
                subscription.validate(description)?;
                event.validate()
            }
            Self::Publish { subscription, event, finding, signature, key, .. } => {
                subscription.validate(description)?;
                if !description.publish_kinds.contains(&subscription.event_kind) {
                    return Err(PluginError::new(
                        ErrorKind::Unsupported,
                        "Публикация для этого типа событий недоступна.",
                    ));
                }
                event.validate()?;
                finding.validate()?;
                check(
                    (signature.is_empty() || single(signature, 256)) && single(key, 256),
                    "Публикации нужен постоянный ключ. Подпись может быть пустой или занимать одну строку до 256 байт.",
                )
            }
        }
    }

    pub fn validate_reply(&self, reply: &Reply) -> Result<(), PluginError> {
        match (self, reply) {
            (Self::Describe, Reply::Description(d)) => d.validate(),
            (Self::Poll { cursor, .. }, Reply::Page(page)) => {
                check(
                    page.events.len() <= 100
                        && optional_line(page.next_cursor.as_deref(), 4096)
                        && optional_line(page.checkpoint.as_deref(), 4096)
                        && (page.next_cursor.is_none() || page.next_cursor != *cursor),
                    "Некорректная страница событий или повтор текущего курсора.",
                )?;
                page.events.iter().try_for_each(Event::validate)
            }
            (Self::Inspect { .. } | Self::ReadContext { .. }, Reply::Material(m)) => check(
                (single(&m.version, 256) || (!m.available && m.version.is_empty()))
                    && m.text.len() <= 128 * 1024
                    && !m.text.contains('\0')
                    && (!m.available || !m.text.trim().is_empty()),
                "Некорректный материал события или превышен лимит 128 КиБ.",
            ),
            (Self::Publish { .. }, Reply::Published(r)) => check(
                single(&r.id, 256) && r.url.as_deref().is_none_or(link),
                "Некорректное подтверждение публикации.",
            ),
            _ => Err(PluginError::invalid("Тип ответа плагина не соответствует запросу.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::protocol::{Material, Page};

    fn event() -> Event {
        Event {
            id: "42".into(),
            version: "abc".into(),
            title: "Patch".into(),
            url: String::new(),
            source_branch: None,
            target_branch: None,
        }
    }

    fn subscription() -> Subscription {
        Subscription {
            repository: "team/project".into(),
            event_kind: "pipeline".into(),
            branches: vec![],
            ignore_drafts: false,
        }
    }

    #[test]
    fn read_only_source_cannot_receive_publish_even_with_a_valid_finding() {
        let description = Description {
            id: "source".into(),
            name: "Observer".into(),
            event_kinds: vec!["pipeline".into()],
            publish_kinds: vec![],
            capabilities: vec![Capability::Poll, Capability::Inspect],
        };
        description.validate().unwrap();
        let request = Request::Publish {
            subscription: subscription(),
            event: event(),
            finding: Finding {
                severity: None, body: "Комментарий".into(), position: None
            },
            signature: "🔎 Codex".into(),
            key: "key".into(),
            reconcile_only: false,
        };
        assert_eq!(request.validate(&description).unwrap_err().kind, ErrorKind::Unsupported);
    }

    #[test]
    fn repeated_page_cursor_and_login_in_an_event_link_are_rejected() {
        let poll = Request::Poll { subscription: subscription(), cursor: Some("two".into()) };
        let page = |event, cursor| {
            Reply::Page(Page {
                events: vec![event],
                next_cursor: Some(String::from(cursor)),
                checkpoint: None,
            })
        };
        assert!(poll.validate_reply(&page(event(), "two")).is_err());
        let mut private = event();
        private.url = "https://user:token@example.org/projects/42".into();
        assert!(poll.validate_reply(&page(private, "three")).is_err());
    }

    #[test]
    fn inspect_accepts_unavailable_events_and_utf8_ci_traces_with_terminal_colors() {
        let inspect = Request::Inspect { subscription: subscription(), event: event() };
        for material in [
            Material { available: false, version: String::new(), text: String::new() },
            Material {
                available: true, version: "abc".into(), text: "\x1b[31mСбой\x1b[0m".into()
            },
        ] {
            inspect.validate_reply(&Reply::Material(material)).unwrap();
        }
    }
}
