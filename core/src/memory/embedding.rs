use anyhow::Result;
#[cfg(not(feature = "embeddings"))]
use anyhow::bail;
#[cfg(feature = "embeddings")]
use parking_lot::Mutex;

#[cfg(feature = "embeddings")]
use fastembed::{InitOptions, TextEmbedding};

pub struct EmbeddingModel {
    #[cfg(feature = "embeddings")]
    model_name: String,
    #[cfg(feature = "embeddings")]
    inner: Mutex<Option<TextEmbedding>>,
}

impl EmbeddingModel {
    pub fn new(model_name: &str) -> Result<Self> {
        #[cfg(not(feature = "embeddings"))]
        let _ = model_name;
        Ok(Self {
            #[cfg(feature = "embeddings")]
            model_name: model_name.to_string(),
            #[cfg(feature = "embeddings")]
            inner: Mutex::new(None),
        })
    }

    pub fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        #[cfg(feature = "embeddings")]
        {
            let mut guard = self.inner.lock();
            if guard.is_none() {
                tracing::info!(
                    "loading embedding model: {} (first use — this may take a moment)",
                    self.model_name
                );
                let model_enum = match self.model_name.as_str() {
                    "BAAI/bge-small-en-v1.5" => fastembed::EmbeddingModel::BGESmallENV15,
                    "BAAI/bge-base-en-v1.5" => fastembed::EmbeddingModel::BGEBaseENV15,
                    "sentence-transformers/all-MiniLM-L6-v2" => {
                        fastembed::EmbeddingModel::AllMiniLML6V2
                    }
                    _ => fastembed::EmbeddingModel::BGESmallENV15,
                };
                let cache_dir = crate::paths::get_agverse_dir().join("models");
                let init_options = InitOptions::new(model_enum).with_cache_dir(cache_dir);
                *guard = Some(TextEmbedding::try_new(init_options)?);
            }
            let model = guard.as_mut().unwrap();
            let embeddings = model.embed(texts, None)?;
            Ok(embeddings)
        }
        #[cfg(not(feature = "embeddings"))]
        {
            let _ = texts;
            bail!("embeddings feature not enabled in this build")
        }
    }

    pub fn embed_single(&self, text: &str) -> Result<Vec<f32>> {
        let embeddings = self.embed(&[text.to_string()])?;
        Ok(embeddings.into_iter().next().unwrap_or_default())
    }

    pub fn dimension(&self) -> usize {
        384
    }
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }

    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let norm_a: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let norm_b: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();

    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }

    dot / (norm_a * norm_b)
}

pub fn embedding_to_bytes(embedding: &[f32]) -> Vec<u8> {
    embedding.iter().flat_map(|f| f.to_le_bytes()).collect()
}

pub fn bytes_to_embedding(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}
