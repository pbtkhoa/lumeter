use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::model::Usage;

use super::accumulate::project_key_and_name;
use super::slice::Slice;

const AGENT_ORDER: [&str; 3] = ["Claude Code", "Codex CLI", "Antigravity"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterGroup {
    Agent,
    Model,
    Project,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    agents: BTreeSet<String>,
    models: BTreeSet<String>,
    projects: BTreeSet<String>,
}

impl Filter {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.selected_count() == 0
    }

    #[must_use]
    pub fn selected_count(&self) -> usize {
        self.agents.len() + self.models.len() + self.projects.len()
    }

    #[must_use]
    pub fn is_selected(&self, group: FilterGroup, value: &str) -> bool {
        self.group(group).contains(value)
    }

    pub fn toggle(&mut self, group: FilterGroup, value: &str) {
        let set = self.group_mut(group);
        if !set.remove(value) {
            set.insert(value.to_string());
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[must_use]
    pub fn keeps_agent(&self, agent: &str) -> bool {
        self.agents.is_empty() || self.agents.contains(agent)
    }

    #[must_use]
    pub fn keeps_project(&self, project_key: &str) -> bool {
        self.projects.is_empty() || self.projects.contains(project_key)
    }

    #[must_use]
    pub fn keeps_model(&self, model: &str) -> bool {
        self.models.is_empty() || self.models.contains(model)
    }

    #[must_use]
    pub fn agents(&self) -> &BTreeSet<String> {
        &self.agents
    }

    #[must_use]
    pub fn models(&self) -> &BTreeSet<String> {
        &self.models
    }

    #[must_use]
    pub fn projects(&self) -> &BTreeSet<String> {
        &self.projects
    }

    fn group(&self, group: FilterGroup) -> &BTreeSet<String> {
        match group {
            FilterGroup::Agent => &self.agents,
            FilterGroup::Model => &self.models,
            FilterGroup::Project => &self.projects,
        }
    }

    fn group_mut(&mut self, group: FilterGroup) -> &mut BTreeSet<String> {
        match group {
            FilterGroup::Agent => &mut self.agents,
            FilterGroup::Model => &mut self.models,
            FilterGroup::Project => &mut self.projects,
        }
    }

    pub(super) fn apply(&self, mut slices: Vec<Slice>) -> Vec<Slice> {
        slices.retain(|s| self.keeps_agent(&s.agent) && self.keeps_project(&s.project_key));
        if self.models.is_empty() {
            return slices;
        }
        let kept_turns: HashSet<String> = slices
            .iter()
            .filter(|s| self.models.contains(&s.model))
            .map(|s| s.turn_id.clone())
            .collect();
        slices.retain(|s| kept_turns.contains(&s.turn_id));
        for slice in &mut slices {
            if !self.models.contains(&slice.model) {
                slice.usage = Usage::default();
                slice.counts_usage = false;
            }
        }
        slices
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectChoice {
    pub key: String,
    pub name: String,
    pub search_text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterChoices {
    pub agents: Vec<String>,
    pub models: Vec<String>,
    pub projects: Vec<ProjectChoice>,
}

impl FilterChoices {
    pub(super) fn from_slices(slices: &[Slice], filter: &Filter) -> Self {
        let mut agents: BTreeSet<String> = BTreeSet::new();
        let mut models: BTreeSet<String> = BTreeSet::new();
        let mut projects: BTreeMap<String, String> = BTreeMap::new();
        for slice in slices {
            if !agents.contains(&slice.agent) {
                agents.insert(slice.agent.clone());
            }
            if !models.contains(&slice.model) {
                models.insert(slice.model.clone());
            }
            if !projects.contains_key(&slice.project_key) {
                projects.insert(slice.project_key.clone(), slice.project_name.clone());
            }
        }
        agents.extend(filter.agents.iter().cloned());
        models.extend(filter.models.iter().cloned());
        for key in &filter.projects {
            projects
                .entry(key.clone())
                .or_insert_with(|| project_key_and_name(Some(key), None).1);
        }

        let mut agents: Vec<String> = agents.into_iter().collect();
        agents.sort_by_key(|a| {
            (
                AGENT_ORDER
                    .iter()
                    .position(|o| o == a)
                    .unwrap_or(usize::MAX),
                a.clone(),
            )
        });
        let mut projects: Vec<ProjectChoice> = projects
            .into_iter()
            .map(|(key, name)| ProjectChoice {
                search_text: name.to_lowercase(),
                key,
                name,
            })
            .collect();
        projects.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.key.cmp(&b.key))
        });
        Self {
            agents,
            models: models.into_iter().collect(),
            projects,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSearch {
    text: String,
    needle: String,
}

impl PromptSearch {
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim();
        (!text.is_empty()).then(|| Self {
            text: text.to_string(),
            needle: text.to_lowercase(),
        })
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn matches(&self, prompt_line: &str) -> bool {
        prompt_line.to_lowercase().contains(&self.needle)
    }
}
