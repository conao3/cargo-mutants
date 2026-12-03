// Copyright 2025 Martin Pool

//! Annotations: machine-readable messages that can e.g. cause mutants to be flagged in PRs.

use std::env;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;

use anyhow::Context;
use clap::ValueEnum;
use itertools::Itertools;

use crate::Result;
use crate::mutant::Mutant;
use crate::outcome::{LabOutcome, SummaryOutcome};

/// The most mutants listed in each section of the job summary.
///
/// GitHub limits the summary of each step to 1MiB.
const JOB_SUMMARY_MAX_MUTANTS: usize = 1000;

/// Kind of error annotations to emit.
#[derive(Default, Debug, Clone, Copy, Eq, PartialEq, ValueEnum)]
#[value(rename_all = "lower")]
pub enum AutoAnnotation {
    /// No annotations.
    None,
    /// Auto detect from the execution environment.
    #[default]
    Auto,
    /// GitHub annotations.
    GitHub,
}

#[derive(Default, Debug, Clone, Copy, Eq, PartialEq)]
pub enum ResolvedAnnotation {
    /// No annotations.
    #[default]
    None,
    /// GitHub annotations.
    GitHub,
}

impl AutoAnnotation {
    /// Resolve the auto setting by auto-detecting CI environments.
    pub fn resolve(self) -> ResolvedAnnotation {
        match self {
            AutoAnnotation::Auto => {
                if env::var("GITHUB_ACTION").is_ok() {
                    ResolvedAnnotation::GitHub
                } else {
                    ResolvedAnnotation::None
                }
            }
            AutoAnnotation::GitHub => ResolvedAnnotation::GitHub,
            AutoAnnotation::None => ResolvedAnnotation::None,
        }
    }
}

impl ResolvedAnnotation {
    /// Format a message about this mutant being missed.
    pub fn format(self, mutant: &Mutant) -> String {
        match self {
            ResolvedAnnotation::None => String::new(),
            ResolvedAnnotation::GitHub => {
                // https://docs.github.com/en/actions/reference/workflow-commands-for-github-actions#setting-a-warning-message
                format!(
                    "::warning file={file},line={line},col={col},endLine={endline},endCol={endcol},title={title}:: {message}\n",
                    file = mutant.source_file.tree_relative_slashes(),
                    line = mutant.span.start.line,
                    col = mutant.span.start.column,
                    endline = mutant.span.end.line,
                    endcol = mutant.span.end.column,
                    message = mutant.describe_change(),
                    title = "Missed mutant",
                )
            }
        }
    }

    /// Append a Markdown summary of the run to the GitHub Actions job summary.
    ///
    /// This does nothing unless GitHub annotations are enabled and `$GITHUB_STEP_SUMMARY`
    /// names the summary file.
    ///
    /// <https://docs.github.com/en/actions/reference/workflow-commands-for-github-actions#adding-a-job-summary>
    pub fn write_job_summary(self, lab_outcome: &LabOutcome, summary_line: &str) -> Result<()> {
        if self != ResolvedAnnotation::GitHub {
            return Ok(());
        }
        let Some(path) = env::var_os("GITHUB_STEP_SUMMARY") else {
            return Ok(());
        };
        let mutants_with = |summary: SummaryOutcome| {
            lab_outcome
                .outcomes
                .iter()
                .filter(|outcome| outcome.summary() == summary)
                .filter_map(|outcome| outcome.scenario.mutant())
                .collect_vec()
        };
        let markdown = format_job_summary(
            summary_line,
            &mutants_with(SummaryOutcome::MissedMutant),
            &mutants_with(SummaryOutcome::Timeout),
        );
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| file.write_all(markdown.as_bytes()))
            .with_context(|| format!("append job summary to {}", path.to_string_lossy()))
    }
}

/// Format the job summary: the overall result, then the missed mutants and timeouts in
/// source order.
fn format_job_summary(summary_line: &str, missed: &[&Mutant], timeouts: &[&Mutant]) -> String {
    let mut markdown = format!("## cargo-mutants\n\n{summary_line}\n");
    for (title, mutants) in [("Missed mutants", missed), ("Timeouts", timeouts)] {
        if mutants.is_empty() {
            continue;
        }
        write!(markdown, "\n### {title}\n\n```text\n").unwrap();
        for mutant in mutants
            .iter()
            .sorted_by_key(|mutant| {
                (
                    mutant.source_file.tree_relative_slashes(),
                    mutant.span.start.line,
                    mutant.span.start.column,
                    mutant.describe_change(),
                )
            })
            .take(JOB_SUMMARY_MAX_MUTANTS)
        {
            markdown.push_str(&mutant.name(true));
            markdown.push('\n');
        }
        markdown.push_str("```\n");
        if mutants.len() > JOB_SUMMARY_MAX_MUTANTS {
            write!(
                markdown,
                "\n{} more are listed in `mutants.out`.\n",
                mutants.len() - JOB_SUMMARY_MAX_MUTANTS
            )
            .unwrap();
        }
    }
    markdown
}

#[cfg(test)]
mod tests {
    use crate::{
        options::Options,
        test_util::{single_threaded_remove_env_var, single_threaded_set_env_var},
        visit::mutate_source_str,
    };

    use super::*;

    use pretty_assertions::assert_eq;
    use rusty_fork::rusty_fork_test;

    rusty_fork_test! {
        #[test]
        fn resolve_auto_not_on_github() {
            single_threaded_remove_env_var("GITHUB_ACTION");
            assert_eq!(AutoAnnotation::Auto.resolve(), ResolvedAnnotation::None);
        }

        #[test]
        fn resolve_auto_github_isolated() {
            single_threaded_set_env_var("GITHUB_ACTION", "something");
            assert_eq!(AutoAnnotation::Auto.resolve(), ResolvedAnnotation::GitHub);
        }
    }

    #[test]
    fn resolve_simple() {
        assert_eq!(AutoAnnotation::None.resolve(), ResolvedAnnotation::None);
        assert_eq!(AutoAnnotation::GitHub.resolve(), ResolvedAnnotation::GitHub);
    }

    #[test]
    fn format_mutant_annotation() {
        let mutants = mutate_source_str("fn foo() { 1 + 2; }", &Options::default()).unwrap();
        let formatted = ResolvedAnnotation::GitHub.format(&mutants[0]);
        assert_eq!(
            formatted,
            "::warning file=src/main.rs,line=1,col=12,endLine=1,endCol=18,title=Missed mutant:: replace foo with ()\n"
        );
    }

    #[test]
    fn format_job_summary_lists_missed_mutants_and_timeouts_in_source_order() {
        let mutants = mutate_source_str(
            "fn foo() -> bool { true }\nfn bar() -> u32 { 1 + 2 }\n",
            &Options::default(),
        )
        .unwrap();
        let missed = mutants
            .iter()
            .filter(|mutant| mutant.name(false).contains(" bar"))
            .rev()
            .collect_vec();
        let timeouts = mutants
            .iter()
            .filter(|mutant| mutant.name(false).contains(" foo"))
            .collect_vec();
        assert_eq!(
            format_job_summary("5 mutants tested: 4 missed, 1 timeouts", &missed, &timeouts),
            "## cargo-mutants\n\n5 mutants tested: 4 missed, 1 timeouts\n\n\
             ### Missed mutants\n\n```text\n\
             src/main.rs:2:19: replace bar -> u32 with 0\n\
             src/main.rs:2:19: replace bar -> u32 with 1\n\
             src/main.rs:2:21: replace + with * in bar\n\
             src/main.rs:2:21: replace + with - in bar\n\
             ```\n\n\
             ### Timeouts\n\n```text\n\
             src/main.rs:1:20: replace foo -> bool with false\n\
             ```\n"
        );
    }

    #[test]
    fn format_job_summary_lists_at_most_job_summary_max_mutants() {
        let mut source = String::new();
        for i in 0..JOB_SUMMARY_MAX_MUTANTS {
            writeln!(source, "fn f{i}() -> u32 {{ 7 }}").unwrap();
        }
        let mutants = mutate_source_str(&source, &Options::default()).unwrap();
        assert!(mutants.len() > JOB_SUMMARY_MAX_MUTANTS);
        let missed = mutants.iter().collect_vec();
        let markdown = format_job_summary("summary", &missed, &[]);
        assert_eq!(
            markdown
                .lines()
                .filter(|line| line.starts_with("src/"))
                .count(),
            JOB_SUMMARY_MAX_MUTANTS
        );
        assert!(markdown.ends_with(&format!(
            "```\n\n{} more are listed in `mutants.out`.\n",
            mutants.len() - JOB_SUMMARY_MAX_MUTANTS
        )));

        let exactly_max = &missed[..JOB_SUMMARY_MAX_MUTANTS];
        assert!(format_job_summary("summary", exactly_max, &[]).ends_with("```\n"));
    }

    #[test]
    fn format_job_summary_without_missed_mutants_is_only_the_summary_line() {
        assert_eq!(
            format_job_summary("2 mutants tested: 2 caught", &[], &[]),
            "## cargo-mutants\n\n2 mutants tested: 2 caught\n"
        );
    }
}
