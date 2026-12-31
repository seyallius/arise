//! Unprivileged self-update preflight, download, verification and deployment handoff.

use super::*;
use crate::self_update::{self as release, Fetcher, HttpFetcher, Prepared};
use semver::Version;

const USAGE: &str = "Usage: arise self-update [--check] [--restart]";

type DeployCallback<'a> = dyn FnMut(&str, &[u8]) -> Result<(), String> + 'a;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub check: bool,
    pub restart: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Summary {
    Check { current: Version, latest: Version },
    UpToDate { current: Version },
    Updated { version: Version },
}

pub(super) fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    for arg in args {
        match arg.as_str() {
            "--check" => {
                if options.check {
                    return Err(USAGE.into());
                }
                options.check = true;
            }
            "--restart" => {
                if options.restart {
                    return Err(USAGE.into());
                }
                options.restart = true;
            }
            _ => return Err(USAGE.into()),
        }
    }
    if options.check && options.restart {
        return Err("cannot combine --check and --restart".into());
    }
    Ok(options)
}

pub(super) async fn execute_with<F: Fetcher>(
    fetcher: &F,
    current: &Version,
    options: Options,
    deploy: &mut DeployCallback<'_>,
) -> Result<Summary, String> {
    if options.check {
        let latest = release::latest_version(fetcher)
            .await
            .map_err(|error| error.to_string())?;
        return Ok(Summary::Check {
            current: current.clone(),
            latest,
        });
    }
    match release::prepare_update(fetcher, current)
        .await
        .map_err(|error| error.to_string())?
    {
        Prepared::UpToDate => Ok(Summary::UpToDate {
            current: current.clone(),
        }),
        Prepared::Ready { version, binary } => {
            let mode = if options.restart {
                "update-restart"
            } else {
                "update"
            };
            deploy(mode, &binary)?;
            Ok(Summary::Updated { version })
        }
    }
}

pub(super) async fn run(args: Vec<String>) -> Result<(), String> {
    let options = parse_options(&args)?;
    let _uid = operator_uid()?;
    let current = release::current_version().map_err(|error| error.to_string())?;
    let fetcher = HttpFetcher::new().map_err(|error| error.to_string())?;
    let mut deploy = |mode: &str, binary: &[u8]| deployment::deploy_downloaded(mode, binary);
    let summary = execute_with(&fetcher, &current, options, &mut deploy).await?;
    match summary {
        Summary::Check { current, latest } => {
            println!("Current version: {current}");
            println!("Latest release: {latest}");
            if latest <= current {
                println!("arise is up to date.");
            } else {
                println!("An update is available.");
            }
        }
        Summary::UpToDate { current } => println!("arise is up to date ({current})."),
        Summary::Updated { version } => println!("arise was updated to {version}."),
    }
    Ok(())
}
