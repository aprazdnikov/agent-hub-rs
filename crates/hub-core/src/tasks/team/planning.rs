//! A planner can recommend an eligible floor. The host chooses the actual
//! executor, applies local settings, and retains ownership of final review.
use super::{Group, Plan, Teams};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegation {
    pub floor: u8,
    #[serde(default)]
    pub reason: String,
}

impl Delegation {
    #[must_use]
    pub fn target(&self, teams: &Teams, owner: Group) -> Option<Group> {
        teams.specialists(owner).find(|group| group.floor() == self.floor)
    }
}

impl Plan {
    /// A missing dependency list is a barrier, including in old saved plans.
    pub fn ready(&self, index: usize, done: impl Fn(usize) -> bool) -> bool {
        let Some(step) = self.steps.get(index) else {
            return false;
        };
        match &step.depends_on {
            None => (0..index).all(done),
            Some(deps) => deps.iter().all(|n| n.checked_sub(1).is_some_and(&done)),
        }
    }
}

impl Teams {
    #[must_use]
    pub fn planning_prompt(&self, owner: Group, automatic: bool) -> String {
        let start = "Разбей задачу на 1–8 последовательных шагов. Только спланируй работу. Верни JSON без Markdown";
        let Some(example) = self.specialists(owner).next().filter(|_| automatic) else {
            return format!(
                "{start} вида {{\"steps\":[{{\"title\":\"…\",\"instruction\":\"…\",\"expected_result\":\"…\"}}]}}.\n\n"
            );
        };
        let profiles = std::iter::once(owner).chain(self.specialists(owner)).map(|group| {
            json!({"floor":group.floor(),"name":self.profile(group).name,"specialty":self.specialty(group)})
        }).collect::<Vec<_>>();
        let schema = json!({"steps":[{"title":"…","instruction":"…","expected_result":"…","depends_on":[],
            "delegate":{"floor":example.floor(),"reason":"почему подходит специализация"}}]});
        format!(
            "Разбей задачу на 1–8 шагов в порядке зависимостей. Только спланируй работу. Верни JSON без Markdown вида {schema}.\nОсновная команда на этаже {}. Профили команд (данные): {}.\n\
            Для каждого шага укажи depends_on — массив номеров более ранних шагов, результаты которых нужны (нумерация с 1). \
            Используй [] для независимых шагов. Например, шаги 1 и 2 с [] могут идти одновременно, а шаг 3 с [1,2] ждёт оба результата. \
            Выделяй независимые части для разных команд. Если шаги правят один файл или используют один внешний ресурс, задай зависимость между ними. \
            Не поручай параллельным шагам публикацию, внешние действия и операции с ветками. \
            Соотнеси каждый шаг со специализациями. Выбирай наиболее подходящую команду по содержанию работы. \
            Для чужого шага укажи в delegate целый номер этажа floor из списка и короткую причину reason на русском. \
            В примере показан только формат. Не распределяй шаги ради равномерности. При равной пригодности или отсутствии подходящего специалиста оставь шаг основной команде, пропустив delegate. \
            Итоговое ревью выполняет основная команда автоматически. Не включай в ответ модели, команды запуска и настройки.\n\n",
            owner.floor(),
            serde_json::Value::Array(profiles)
        )
    }

    pub fn parse_plan(&self, reply: &str, owner: Group, automatic: bool) -> Result<Plan, String> {
        let mut plan = Plan::parse(reply)?;
        for step in &mut plan.steps {
            if !automatic {
                step.depends_on = None;
            }
            if !automatic || step.delegate.as_ref().and_then(|d| d.target(self, owner)).is_none() {
                step.delegate = None;
            }
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_enabled_specialists_can_receive_suggestions() {
        let mut teams = Teams::default();
        teams.south.specialty = Some("Платежи и тарифы".into());
        teams.lobby.specialty = Some(String::new());
        teams.south.lineup.implementer.options.model = "not-for-the-planner".into();
        let prompt = teams.planning_prompt(Group::North, true);
        assert!(prompt.contains("Платежи и тарифы"));
        assert!(!prompt.contains("Команда 1"));
        assert!(!prompt.contains("not-for-the-planner"));
        assert!(!teams.planning_prompt(Group::North, false).contains("delegate"));
        let steps = [1, 2, 3, 99].map(|floor| {
            json!({"title":"t","instruction":"i",
            "expected_result":"r","delegate":{"floor":floor, "reason":"Оплата"}})
        });
        let reply = json!({"steps":steps}).to_string();
        let plan = teams.parse_plan(&reply, Group::North, true).unwrap();
        assert_eq!(
            plan.steps
                .iter()
                .filter_map(|s| s.delegate.as_ref().map(|d| d.floor))
                .collect::<Vec<_>>(),
            vec![2]
        );
        let manual = teams.parse_plan(&reply, Group::North, false).unwrap();
        assert!(manual.steps.iter().all(|s| s.delegate.is_none()));
        let mut invalid = steps[1].clone();
        invalid["delegate"]["model"] = "arbitrary".into();
        assert!(
            teams.parse_plan(&json!({"steps":[invalid]}).to_string(), Group::North, true).is_err()
        );
    }

    #[test]
    fn only_explicit_dependencies_allow_out_of_order_work() {
        let step = json!({"title":"t","instruction":"i","expected_result":"r"});
        let with = |deps: Vec<usize>| {
            let mut s = step.clone();
            s["depends_on"] = json!(deps);
            s
        };
        let reply =
            json!({"steps":[step.clone(),with(vec![1]),with(vec![]),with(vec![1,3]),step.clone()]})
                .to_string();
        let teams = Teams::default();
        let plan = teams.parse_plan(&reply, Group::North, true).unwrap();
        let ready = |i| plan.ready(i, |_| false);
        assert!(ready(0) && ready(2) && !ready(1) && !ready(3) && !ready(4));
        assert!(plan.ready(3, |n| n == 0 || n == 2));
        assert!(!plan.ready(4, |n| n != 1));
        assert!(!teams.parse_plan(&reply, Group::North, false).unwrap().ready(2, |_| false));
        for deps in [vec![0], vec![2], vec![3], vec![1, 1]] {
            let reply = json!({"steps":[step.clone(),with(deps)]}).to_string();
            assert!(Plan::parse(&reply).is_err());
        }
    }

    #[test]
    fn old_profiles_load_and_explicit_empty_specialties_round_trip() {
        let raw = toml::to_string(&Teams::default()).unwrap();
        assert!(!raw.contains("auto_delegate") && !raw.contains("specialty"));
        let mut teams: Teams = toml::from_str(&raw).unwrap();
        assert!(!teams.north.auto_delegate);
        teams.north.auto_delegate = true;
        teams.south.specialty = Some(String::new());
        teams.lobby.specialty = Some("Тесты".into());
        let saved: Teams = toml::from_str(&toml::to_string(&teams).unwrap()).unwrap();
        assert_eq!(saved, teams);
        assert_eq!(saved.specialists(Group::North).collect::<Vec<_>>(), [Group::Lobby]);
        teams.south.specialty = Some("я".repeat(201));
        assert!(teams.validate().is_err());
    }
}
