//! Saving what the new-task form asks for (SPEC §4.4 "New-task form"): a task, and first its
//! project if that is new.

use super::{Repo, Tracker};

/// A task to create.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTask {
    pub project: Target,
    pub title: String,
    pub summary: String,
    /// The names of the task's repos.
    pub repos: Vec<String>,
}

/// The project a new task goes into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// By its folder's name.
    Existing(String),
    /// Created first, with these repos.
    New { title: String, repos: Vec<Repo> },
}

/// The task that was created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub task_id: String,
}

/// Why no task was created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    /// The folder name of the project that was created all the same: trying again must add the
    /// task to it, not make another.
    pub project: Option<String>,
    pub why: String,
}

/// A title as compared: its words, in lower case.
pub fn same_title(a: &str, b: &str) -> bool {
    let words = |s: &str| {
        let words: Vec<String> = s.split_whitespace().map(str::to_lowercase).collect();
        words
    };
    words(a) == words(b)
}

pub fn save(tracker: &mut Tracker, new: &NewTask) -> Result<Saved, Failed> {
    let mut created = None;
    let fail = |project: &Option<String>, why: String| Failed {
        project: project.clone(),
        why,
    };
    let slug = match &new.project {
        Target::Existing(slug) => slug.clone(),
        Target::New { title, repos } => {
            // Another instance, an agent or an editor may have made it since the form looked.
            tracker.poll();
            if tracker
                .projects()
                .iter()
                .any(|p| same_title(&p.doc.title, title))
            {
                return Err(fail(&None, format!("A project {title:?} exists by now")));
            }
            let project = tracker
                .create_project(title, "", repos)
                .map_err(|e| fail(&None, format!("{e:#}")))?;
            created = Some(project.slug.clone());
            project.slug
        }
    };
    let task = tracker
        .create_task(&slug, &new.title, &new.summary, &new.repos)
        .map_err(|e| fail(&created, format!("{e:#}")))?;
    Ok(Saved { task_id: task.id })
}

#[cfg(test)]
mod tests {
    use super::super::TempDir;
    use super::*;

    fn new_project(title: &str, task: &str) -> NewTask {
        NewTask {
            project: Target::New {
                title: title.into(),
                repos: vec![Repo {
                    name: "api".into(),
                    path: Some("~/code/api".into()),
                }],
            },
            title: task.into(),
            summary: "Why.".into(),
            repos: vec!["api".into()],
        }
    }

    #[test]
    fn a_new_project_is_created_with_its_first_task() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(tmp.0.join("tracker"));
        let saved = save(&mut tracker, &new_project("Pond", "Dig")).unwrap();
        let project = &tracker.projects()[0];
        assert_eq!(project.doc.title, "Pond");
        assert_eq!(project.doc.repos[0].path.as_deref(), Some("~/code/api"));
        let task = &project.tasks[0].doc;
        assert_eq!(task.id.as_deref(), Some(saved.task_id.as_str()));
        assert_eq!(
            (&*task.title, &*task.summary, task.repos[0].name.as_str()),
            ("Dig", "Why.", "api")
        );
    }

    /// The project's name was free when the form looked, and isn't any more.
    #[test]
    fn a_project_that_exists_by_now_is_not_made_twice() {
        let tmp = TempDir::new();
        tmp.write(
            "projects/pond/PROJECT.md",
            "---\nid: p1\n---\n# The  Pond\n",
        );
        let mut tracker = Tracker::new(&tmp.0);
        let failed = save(&mut tracker, &new_project("the pond", "Dig")).unwrap_err();
        assert_eq!(failed.project, None);
        assert!(failed.why.contains("exists"), "{}", failed.why);
        assert_eq!(tracker.projects().len(), 1);
        assert!(tracker.projects()[0].tasks.is_empty());
    }

    #[test]
    fn a_task_that_fails_reports_the_project_that_was_made() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(&tmp.0);
        let failed = save(&mut tracker, &new_project("Pond", " ")).unwrap_err();
        assert_eq!(failed.project.as_deref(), Some("pond"));
        assert!(failed.why.contains("title"), "{}", failed.why);
        assert_eq!(tracker.projects().len(), 1);

        let retry = NewTask {
            project: Target::Existing("pond".into()),
            title: "Dig".into(),
            summary: String::new(),
            repos: Vec::new(),
        };
        save(&mut tracker, &retry).unwrap();
        assert_eq!(tracker.projects().len(), 1);
        assert_eq!(tracker.projects()[0].tasks.len(), 1);
    }

    #[test]
    fn a_missing_project_is_reported() {
        let tmp = TempDir::new();
        let mut tracker = Tracker::new(&tmp.0);
        let new = NewTask {
            project: Target::Existing("gone".into()),
            title: "Dig".into(),
            summary: String::new(),
            repos: Vec::new(),
        };
        let failed = save(&mut tracker, &new).unwrap_err();
        assert!(failed.why.contains("no project"), "{}", failed.why);
    }
}
