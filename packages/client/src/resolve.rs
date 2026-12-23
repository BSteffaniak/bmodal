//! Turning what a person types (an app's name, or any Modal id) into a log
//! scope.

use bmodal_proto::api;

use crate::logs::LogScope;
use crate::{Client, ClientError, Result};

/// Something a person named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Its logs.
    pub scope: LogScope,
    /// What to call it.
    pub title: String,
}

impl Client {
    /// Find what `target` names: an app's name in `environment`, or an
    /// `ap-`, `fu-`, `fc-` or `ta-` id.
    ///
    /// # Errors
    ///
    /// * [`ClientError::NotFound`] if there is nothing by that name
    /// * [`ClientError`] if a request fails
    pub async fn resolve(&self, target: &str, environment: &str) -> Result<Resolved> {
        let scope = match target.split_once('-').map(|(kind, _)| kind) {
            Some("ap") if is_id(target) => LogScope::app(target),
            Some("fu") if is_id(target) => self.function_scope(target).await?,
            Some("fc") if is_id(target) => self.call_scope(target).await?,
            Some("ta") if is_id(target) => {
                let request = api::TaskGetInfoRequest {
                    task_id: target.to_owned(),
                };
                let app_id = read!(self, task_get_info, request)?.app_id;
                LogScope {
                    container_id: Some(target.to_owned()),
                    ..LogScope::app(app_id)
                }
            }
            _ => LogScope::app(self.app_id(target, environment).await?),
        };
        Ok(Resolved {
            scope,
            title: target.to_owned(),
        })
    }

    /// The id of the app called `name` (or that already is one), deployed or
    /// recently stopped.
    ///
    /// # Errors
    ///
    /// * [`ClientError::NotFound`] if there is no such app
    /// * [`ClientError`] if the request fails
    pub async fn app_id(&self, name: &str, environment: &str) -> Result<String> {
        if name.starts_with("ap-") && is_id(name) {
            return Ok(name.to_owned());
        }
        let request = api::AppGetByDeploymentNameRequest {
            name: name.to_owned(),
            environment_name: environment.to_owned(),
        };
        let found = read!(self, app_get_by_deployment_name, request)?;
        [found.app_id, found.previous_app_id]
            .into_iter()
            .find(|id| !id.is_empty())
            .ok_or_else(|| ClientError::NotFound(format!("no app {name:?} in {environment}")))
    }

    async fn function_scope(&self, function_id: &str) -> Result<LogScope> {
        let request = api::FunctionGetByIdRequest {
            function_id: function_id.to_owned(),
        };
        let app_id = read!(self, function_get_by_id, request)?
            .handle_metadata
            .map(|m| m.app_id)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ClientError::NotFound(format!("no app for {function_id}")))?;
        Ok(LogScope {
            function_id: Some(function_id.to_owned()),
            ..LogScope::app(app_id)
        })
    }

    async fn call_scope(&self, call_id: &str) -> Result<LogScope> {
        let request = api::FunctionCallFromIdRequest {
            function_call_id: call_id.to_owned(),
        };
        let metadata = read!(self, function_call_from_id, request)?
            .metadata
            .filter(|m| !m.app_id.is_empty())
            .ok_or_else(|| ClientError::NotFound(format!("no app for {call_id}")))?;
        Ok(LogScope {
            function_id: Some(metadata.function_id).filter(|id| !id.is_empty()),
            call_id: Some(call_id.to_owned()),
            ..LogScope::app(metadata.app_id)
        })
    }
}

/// Whether `text` has the shape of a Modal id, so an app named `ta-da` still
/// works.
fn is_id(text: &str) -> bool {
    text.split_once('-').is_some_and(|(kind, rest)| {
        kind.len() == 2 && rest.len() >= 20 && rest.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_told_from_names() {
        assert!(is_id("ap-abcdefghABCDEFGH123456"));
        assert!(is_id("ta-01ABCDEFGHJKMNPQRSTVWXYZ01"));
        for name in ["ta-da", "ap-payments-orders-processing-x", "orders"] {
            assert!(!is_id(name), "{name}");
        }
    }
}
