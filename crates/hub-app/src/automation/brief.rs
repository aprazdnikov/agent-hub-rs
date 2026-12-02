//! A bot's own report can read across its enabled grants. Event reviews remain scoped
//! to the triggering tool because their findings can leave the hub.
use super::{
    Job,
    bots::SCHEDULE,
    protocol::{Capability, Event, Material, PluginError, Reply, Request, Subscription},
    source::Source,
    store::Book,
};
use futures::{StreamExt, stream};
use std::fmt::Write as _;

const MAX_RESOURCES: usize = 32;
const MAX_SECTION: usize = 6000;

pub(super) enum Input {
    Event(Box<Source>),
    Brief { event: Option<Box<Source>>, resources: Vec<Resource>, omitted: usize },
}
pub(super) struct Resource {
    name: String,
    instruction: String,
    subscription: Subscription,
    source: Source,
    observed: Vec<Event>,
}
impl Input {
    pub(super) fn for_job(book: &Book, job: &Job) -> Result<Self, String> {
        if job.rule.profile.on_event != super::EventAction::Brief && job.rule.plugin != SCHEDULE {
            return Ok(Self::Event(Box::new(Source::new(book, &job.rule)?)));
        }
        let bot = book
            .bots
            .iter()
            .find(|b| b.id == job.rule.profile.bot && b.enabled)
            .ok_or("Бот отключён или удалён")?;
        let granted = job
            .rule
            .profile
            .context_grants
            .as_ref()
            .ok_or("Состав источников поручения не сохранён")?;
        let current = super::remote::context_grants(bot, |id| {
            book.plugin(id).ok().filter(|p| p.enabled).map(|p| p.registration.as_str())
        })?;
        if granted.iter().any(|(id, scope)| current.get(id) != Some(scope)) {
            return Err("Права на источники поручения изменились".into());
        }
        let tools: Vec<_> = bot.bindings.iter().filter(|t| granted.contains_key(&t.id)).collect();
        let total = tools.iter().map(|t| t.repositories.len()).sum::<usize>();
        let mut resources = Vec::new();
        // Allocate the first resource to every attachment before reading extras.
        for index in 0..tools.iter().map(|t| t.repositories.len()).max().unwrap_or_default() {
            for tool in &tools {
                let Some(repo) = tool.repositories.get(index) else { continue };
                let rule = bot.rule(tool);
                let source = Source::new(book, &rule)?;
                let observed = book
                    .observed
                    .iter()
                    .rev()
                    .filter(|o| o.binding == tool.id && o.repo == *repo)
                    .take(3)
                    .map(|o| o.event.clone())
                    .collect();
                resources.push(Resource {
                    name: tool.name.clone(),
                    instruction: tool.instruction.clone(),
                    subscription: rule.subscription(repo),
                    source,
                    observed,
                });
                if resources.len() == MAX_RESOURCES {
                    break;
                }
            }
            if resources.len() == MAX_RESOURCES {
                break;
            }
        }
        let event = if job.rule.plugin == SCHEDULE {
            None
        } else {
            Some(Box::new(Source::new(book, &job.rule)?))
        };
        Ok(Self::Brief { event, omitted: total - resources.len(), resources })
    }
    pub(super) async fn material(self, job: &Job) -> Result<Material, PluginError> {
        let (event, resources, omitted) = match self {
            Self::Event(source) => return source.inspect(job).await,
            Self::Brief { event, resources, omitted } => (event, resources, omitted),
        };
        let mut text = String::new();
        if let Some(source) = event {
            let material = source.inspect(job).await?;
            let _ = writeln!(
                text,
                "Событие: {} · {}\n{}",
                job.repository, job.event.title, material.text
            );
        }
        if resources.is_empty() && text.is_empty() {
            text.push_str("К поручению не подключены источники с правом передавать контекст.");
        }
        let mut sections = stream::iter(resources).map(Resource::section).buffered(4);
        while let Some(section) = sections.next().await {
            text.push_str(&section);
        }
        if omitted > 0 {
            let _ = writeln!(
                text,
                "Ещё {omitted} ресурсов не вошли в сводку из-за ограничения размера."
            );
        }
        Ok(Material { version: job.event.version.clone(), available: true, text })
    }
}
impl Resource {
    async fn section(self) -> String {
        let mut block = format!("\nИнструмент: {} · {}\n", self.name, self.subscription.repository);
        if !self.instruction.is_empty() {
            let _ = writeln!(block, "Правила подключения: {}", self.instruction);
        }
        match self.read().await {
            Ok(output) => {
                let limit = output.floor_char_boundary(output.len().min(MAX_SECTION));
                block.push_str(&output[..limit]);
                if limit < output.len() {
                    block.push_str("\n[материал сокращён]");
                }
            }
            Err(e) => {
                let _ = writeln!(block, "Источник недоступен: {}", e.message);
            }
        }
        block.push('\n');
        block
    }
    async fn read(&self) -> Result<String, PluginError> {
        if self.source.plugin.description.capabilities.contains(&Capability::ReadContext) {
            let response = self
                .source
                .call(&Request::ReadContext { subscription: self.subscription.clone() })
                .await?;
            return match response {
                Reply::Material(m) if m.available => Ok(m.text),
                Reply::Material(_) => Ok("Материал недоступен.".into()),
                _ => Err(PluginError::invalid("Плагин не вернул контекст")),
            };
        }
        let mut output = String::new();
        for event in &self.observed {
            let reply = self
                .source
                .call(&Request::Inspect {
                    subscription: self.subscription.clone(),
                    event: event.clone(),
                })
                .await?;
            if let Reply::Material(m) = reply
                && m.available
                && m.version == event.version
            {
                let _ = writeln!(output, "{}\n{}", event.title, m.text);
                if output.len() >= MAX_SECTION {
                    break;
                }
            }
        }
        if output.is_empty() {
            output.push_str("Актуальных материалов среди последних наблюдаемых событий нет.");
        }
        Ok(output)
    }
}
