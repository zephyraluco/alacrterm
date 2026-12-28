use completion::service::{RemoteEntry, RemoteSource};
use futures::future::BoxFuture;
use remote_files::SshFs;

pub struct CompletionSource(pub SshFs);

impl RemoteSource for CompletionSource {
    fn home_dir(&self) -> BoxFuture<'static, Result<String, String>> {
        let request = self.0.home_dir();
        Box::pin(async move { request.await.map_err(|e| e.to_string()) })
    }
    fn list_completion_dir(
        &self,
        path: String,
    ) -> BoxFuture<'static, Result<Vec<RemoteEntry>, String>> {
        let request = self.0.list_completion_dir(path);
        Box::pin(async move {
            request
                .await
                .map(|list| {
                    list.into_iter()
                        .map(|entry| RemoteEntry {
                            name: entry.name,
                            is_dir: entry.is_dir,
                        })
                        .collect()
                })
                .map_err(|e| e.to_string())
        })
    }
    fn read_completion_file(&self, path: String) -> BoxFuture<'static, Result<Vec<u8>, String>> {
        let request = self.0.read_completion_file(path);
        Box::pin(async move { request.await.map_err(|e| e.to_string()) })
    }
}
