use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Profile,
    Client,
    Network,
    Service,
    Operation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Setup,
    CoreStartup,
    CoreProcess,
    TunSetup,
    GetHeaders,
    GetBody,
    Validation,
    Publication,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    MissingCore,
    AuthorizationRequired,
    StartFailed,
    ProcessExited,
    HostNetworkUnavailable,
    NetworkChanged,
    SessionInterrupted,
    Timeout,
    AdaptiveLimit,
    RequestFailed,
    InvalidResponse,
    HttpStatus,
    InvalidInput,
    Io,
    Cancelled,
}

#[derive(Clone, Debug, Serialize)]
pub struct Failure {
    pub scope: Scope,
    pub stage: Stage,
    pub cause: Cause,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

impl Failure {
    pub fn new(scope: Scope, stage: Stage, cause: Cause, message: impl Into<String>) -> Self {
        Self {
            scope,
            stage,
            cause,
            message: message.into(),
            line: None,
        }
    }

    pub fn interrupted() -> Self {
        Self::new(
            Scope::Client,
            Stage::CoreProcess,
            Cause::SessionInterrupted,
            "bound core session ended",
        )
    }

    pub fn cancelled() -> Self {
        Self::new(
            Scope::Operation,
            Stage::Setup,
            Cause::Cancelled,
            "operation cancelled",
        )
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}
