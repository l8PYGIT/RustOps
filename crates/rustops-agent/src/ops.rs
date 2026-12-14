use std::collections::HashMap;
use std::sync::RwLock;

use rustops_protocol::{
    AgentResponse, OperationState, OperationStatusView, RpcError, RpcErrorCode,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
struct OperationEntry {
    status: OperationStatusView,
    cancel_token: CancellationToken,
}

#[derive(Debug, Default)]
pub struct OperationRegistry {
    entries: RwLock<HashMap<String, OperationEntry>>,
}

impl OperationRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        op_id: impl Into<String>,
        progress_message: Option<String>,
    ) -> CancellationToken {
        self.register_with_state(op_id, OperationState::Pending, progress_message)
    }

    pub fn register_running(
        &self,
        op_id: impl Into<String>,
        progress_message: Option<String>,
    ) -> CancellationToken {
        self.register_with_state(op_id, OperationState::Running, progress_message)
    }

    fn register_with_state(
        &self,
        op_id: impl Into<String>,
        state: OperationState,
        progress_message: Option<String>,
    ) -> CancellationToken {
        let op_id = op_id.into();
        let token = CancellationToken::new();
        let entry = OperationEntry {
            status: OperationStatusView {
                op_id: op_id.clone(),
                state,
                progress_message,
                finished_result: None,
            },
            cancel_token: token.clone(),
        };
        let mut guard = self.entries.write().expect("operation registry poisoned");
        guard.insert(op_id, entry);
        token
    }

    pub fn remove(&self, op_id: &str) {
        let mut guard = self.entries.write().expect("operation registry poisoned");
        guard.remove(op_id);
    }

    pub fn get_status(&self, op_id: &str) -> Result<OperationStatusView, RpcError> {
        let guard = self.entries.read().expect("operation registry poisoned");
        guard
            .get(op_id)
            .map(|entry| entry.status.clone())
            .ok_or_else(|| RpcError {
                code: RpcErrorCode::NotFound,
                message: format!("operation '{op_id}' not found"),
            })
    }

    pub fn cancel(&self, op_id: &str) -> AgentResponse {
        let mut guard = self.entries.write().expect("operation registry poisoned");
        let child_prefix = format!("{op_id}:");
        let mut cancelled_any = false;

        for (key, entry) in guard.iter_mut() {
            if key != op_id && !key.starts_with(&child_prefix) {
                continue;
            }
            if matches!(
                entry.status.state,
                OperationState::Succeeded | OperationState::Failed | OperationState::Cancelled
            ) {
                continue;
            }
            entry.cancel_token.cancel();
            entry.status.state = OperationState::Cancelled;
            cancelled_any = true;
        }

        AgentResponse::CancelAck {
            op_id: op_id.to_owned(),
            cancelled: cancelled_any,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_matches_exact_and_prefixed_stack_member_ops() {
        let reg = OperationRegistry::new();
        let child_tok = reg.register_running("job-1:api", Some("activating".to_owned()));
        let other_tok = reg.register_running("job-2:api", Some("activating".to_owned()));

        let ack = reg.cancel("job-1");
        assert!(matches!(
            ack,
            AgentResponse::CancelAck {
                cancelled: true,
                ..
            }
        ));
        assert!(child_tok.is_cancelled());
        assert!(!other_tok.is_cancelled());
    }
}
