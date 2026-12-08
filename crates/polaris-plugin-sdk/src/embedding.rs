pub fn normalize(mut vector: Vec<f32>) -> Result<Vec<f32>, String> {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return Err("invalid vector norm".into());
    }
    for x in &mut vector {
        *x /= norm;
    }
    Ok(vector)
}
pub fn cosine(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() {
        None
    } else {
        Some(a.iter().zip(b).map(|(a, b)| a * b).sum())
    }
}

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use crate::plugin_io::Worker;

#[derive(Clone, Serialize, Deserialize)]
pub struct EmbeddingRequest {
    pub texts: Vec<String>,
    pub query: bool,
}

#[derive(Serialize, Deserialize)]
pub struct EmbeddingBatch {
    pub vectors: Vec<Vec<f32>>,
    pub tokens: u32,
}

/// Shared vector capability. Implementations own their configuration and model.
/// A space identifier must change whenever the model or preprocessing changes.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    fn space(&self) -> String;
    fn generation(&self) -> u64 { 0 }
    fn available(&self) -> bool { true }
    /// A capability declaration for all batches on this provider generation.
    /// It must not execute inference or generate a bill.
    async fn guarantees_zero_tokens(&self) -> bool { false }
    async fn prepare(&self, _retry: bool) -> Result<String, String> { Ok("ready".into()) }
    async fn deactivate(&self) {}
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingBatch, String>;
}

/// Generic out-of-process embedding adapter, not tied to a model or device.
pub struct WorkerEmbedding {
    pub worker: Arc<Worker>,
    pub space: String,
}

#[async_trait]
impl EmbeddingProvider for WorkerEmbedding {
    fn space(&self) -> String { self.space.clone() }
    fn generation(&self) -> u64 { Arc::as_ptr(&self.worker) as usize as u64 }
    fn available(&self) -> bool { self.worker.is_alive() }
    async fn guarantees_zero_tokens(&self) -> bool {
        // Older workers have not declared a billing contract.
        self.worker.call("guarantees_zero_tokens", ()).await.unwrap_or(false)
    }
    async fn prepare(&self, retry: bool) -> Result<String, String> {
        self.worker.call_with_timeout("prepare", retry, Duration::from_secs(2)).await.map_err(|e| e.to_string())
    }
    async fn deactivate(&self) {
        let _ = self.worker.call_with_timeout::<()>("deactivate", (), Duration::from_secs(2)).await;
    }
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingBatch, String> {
        self.worker.call("embed", request).await.map_err(|e| e.to_string())
    }
}
