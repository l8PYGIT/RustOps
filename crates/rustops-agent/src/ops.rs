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
        let op_id = op_id.into();
        let token = CancellationToken::new();
        let entry = OperationEntry {
            status: OperationStatusView {
                op_id: op_id.clone(),
                state: OperationState::Pending,
                progress_message,
                finished_result: None,
            },
            cancel_token: token.clone(),
        };
        let mut guard = self.entries.write().expect("operation registry poisoned");
        guard.insert(op_id, entry);
        token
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
        let Some(entry) = guard.get_mut(op_id) else {
            return AgentResponse::CancelAck {
                op_id: op_id.to_owned(),
                cancelled: false,
            };
        };

        if matches!(
            entry.status.state,
            OperationState::Succeeded | OperationState::Failed | OperationState::Cancelled
        ) {
            return AgentResponse::CancelAck {
                op_id: op_id.to_owned(),
                cancelled: false,
            };
        }

        entry.cancel_token.cancel();
        entry.status.state = OperationState::Cancelled;
        AgentResponse::CancelAck {
            op_id: op_id.to_owned(),
            cancelled: true,
        }
    }
}
