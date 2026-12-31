//! `torii project`.

use clap::{ArgGroup, Subcommand};
use hyper::Method;

use super::output::{Format, print};
use super::{
    CliError, limits_cell, providers_cell, table, uncounted_cell, uncounted_setting, warn,
};
use crate::admin::client::Client;
use crate::admin::{
    CreatedProject, Done, NewLimits, NewParallel, NewProject, NewUncounted, ProjectEdit,
    ProjectInfo, Warnings, is_project_name,
};

#[derive(Subcommand)]
pub enum ProjectCommand {
    /// List the projects
    List(Format),
    /// Create a project
    Create {
        name: String,
        /// Providers its keys may use; all of them when absent
        #[arg(long, value_delimiter = ',')]
        providers: Option<Vec<String>>,
        /// A rule its keys share, such as day:requests=500; may be repeated
        #[arg(long = "limit", value_name = "RULE")]
        limits: Vec<String>,
    },
    /// Rename a project or change its providers
    #[command(group(ArgGroup::new("change").required(true).multiple(true)))]
    Edit {
        name: String,
        #[arg(long = "name", value_name = "NEW", group = "change")]
        new_name: Option<String>,
        #[arg(long, value_delimiter = ',', group = "change")]
        providers: Option<Vec<String>>,
        /// Let its keys use every provider
        #[arg(long, group = "change", conflicts_with = "providers")]
        all_providers: bool,
    },
    /// Replace the limit rules a project's keys share; none clears them
    Limit {
        name: String,
        #[arg(value_name = "RULE")]
        rules: Vec<String>,
    },
    /// Stop the project's keys when a request cannot be counted, or let them go on
    Uncounted {
        name: String,
        #[arg(value_parser = ["allow", "refuse"])]
        setting: String,
    },
    /// Let the project's keys have at most <n> requests under way; `default` is the config's cap
    Parallel {
        name: String,
        #[arg(value_name = "n|default", value_parser = super::cap)]
        cap: NewParallel,
    },
    /// Let a project's keys in again
    Enable { name: String },
    /// Refuse every key of a project
    Disable { name: String },
    /// Delete a project that has no keys
    Delete { name: String },
}

pub(super) async fn run(command: ProjectCommand, client: &Client) -> Result<(), CliError> {
    match command {
        ProjectCommand::List(format) => list(&format, client).await?,
        ProjectCommand::Create {
            name,
            providers,
            limits,
        } => {
            let new = NewProject {
                name,
                providers,
                limits,
            };
            let created: CreatedProject = client.send(Method::POST, "/projects", &new).await?;
            eprintln!("created project {}", created.id);
            warn(&created.warnings);
        }
        ProjectCommand::Edit {
            name,
            new_name,
            providers,
            all_providers,
        } => {
            let edit = ProjectEdit {
                name: new_name,
                providers,
                all_providers,
            };
            let target = path(&name, "")?;
            client.send::<Done>(Method::PATCH, &target, &edit).await?;
        }
        ProjectCommand::Limit { name, rules } => {
            let target = path(&name, "/limits")?;
            let new = NewLimits { limits: rules };
            let set: Warnings = client.send(Method::PUT, &target, &new).await?;
            warn(&set.warnings);
        }
        ProjectCommand::Parallel { name, cap } => {
            let target = path(&name, "/parallel")?;
            let set = client.send::<Done>(Method::PUT, &target, &cap).await;
            set.map_err(super::older)?;
        }
        ProjectCommand::Uncounted { name, setting } => {
            let target = path(&name, "/uncounted")?;
            let new = NewUncounted {
                uncounted: uncounted_setting(&setting),
            };
            let set: Warnings = client.send(Method::PUT, &target, &new).await?;
            warn(&set.warnings);
        }
        ProjectCommand::Enable { name } => {
            client.post::<Done>(&path(&name, "/enable")?).await?;
        }
        ProjectCommand::Disable { name } => {
            client.post::<Done>(&path(&name, "/disable")?).await?;
        }
        ProjectCommand::Delete { name } => {
            client.delete::<Done>(&path(&name, "")?).await?;
        }
    }
    Ok(())
}

/// The route of a project. The name goes into it, so it must look like one.
fn path(name: &str, rest: &str) -> Result<String, CliError> {
    if !is_project_name(name) {
        return Err(CliError::ProjectName);
    }
    Ok(format!("/projects/{name}{rest}"))
}

async fn list(format: &Format, client: &Client) -> Result<(), CliError> {
    let projects: Vec<ProjectInfo> = client.get("/projects").await?;
    if format.printed(&projects)? {
        return Ok(());
    }
    let rows: Vec<_> = projects
        .into_iter()
        .map(|project| {
            let enabled = if project.enabled { "yes" } else { "no" };
            let uncounted = uncounted_cell(project.uncounted, project.stopped_until.as_deref());
            [
                project.id.to_string(),
                project.name,
                enabled.to_string(),
                project.keys.to_string(),
                providers_cell(project.providers),
                limits_cell(project.limits),
                uncounted,
                super::cap_cell(project.parallel),
            ]
        })
        .collect();
    let header = [
        "ID",
        "NAME",
        "ENABLED",
        "KEYS",
        "PROVIDERS",
        "LIMITS",
        "UNCOUNTED",
        "PARALLEL",
    ];
    print(&table(header, &rows, "there are no projects"))?;
    Ok(())
}
