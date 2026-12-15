//! Shared test harness utilities for `harn-daemon` integration suites.

pub(crate) mod git;
pub(crate) mod rpc_client;
pub(crate) mod stream;
pub(crate) mod temp;

pub(crate) use git::{git_in, init_git_repo, init_git_repo_with_file, init_unborn_git_repo};
pub(crate) use rpc_client::RpcClient;
pub(crate) use stream::MpscEventStream;
pub(crate) use temp::ShortTempDir;
