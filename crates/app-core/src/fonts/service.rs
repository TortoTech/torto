//! Font discovery and downloads; neither retains loaded faces.
use super::{catalog::catalog, download, store};
use std::{future::Future, path::PathBuf};

pub enum Update {
    Loaded(Vec<bool>),
    Progress(usize, u8),
    Finished(usize, Result<(), String>),
    Stopped,
}

pub struct Report {
    pub cached: Vec<bool>,
    pub downloaded: u32,
    pub error: Option<String>,
}

impl Report {
    pub fn ready(&self) -> bool {
        super::catalog::preload_indices()
            .into_iter()
            .all(|index| self.cached[index])
    }
}

pub async fn run(root: PathBuf, network: bool, send: impl Fn(Update)) -> Report {
    run_indices(root, network, super::catalog::preload_indices(), send).await
}

pub async fn run_indices(
    root: PathBuf,
    network: bool,
    indices: Vec<usize>,
    send: impl Fn(Update),
) -> Report {
    let scan_root = root.clone();
    let cached = match tokio::task::spawn_blocking(move || {
        store::write_licenses(&scan_root);
        store::scan(&scan_root)
    })
    .await
    {
        Ok(cached) => cached,
        Err(error) => {
            for index in indices {
                send(Update::Finished(index, Err(error.to_string())));
            }
            send(Update::Stopped);
            return Report {
                cached: vec![false; catalog().fonts.len()],
                downloaded: 0,
                error: Some(error.to_string()),
            };
        }
    };
    send(Update::Loaded(cached.clone()));
    let report = if network {
        let client = download::client();
        download_missing(cached, &indices, &send, |index| {
            let root = root.clone();
            let client = client.clone();
            let send = &send;
            async move {
                download::fetch(&client?, root, catalog().fonts[index].clone(), |percent| {
                    send(Update::Progress(index, percent));
                })
                .await
            }
        })
        .await
    } else {
        Report {
            cached,
            downloaded: 0,
            error: None,
        }
    };
    send(Update::Stopped);
    report
}

async fn download_missing<F, Fut>(
    mut cached: Vec<bool>,
    indices: &[usize],
    send: &impl Fn(Update),
    fetch: F,
) -> Report
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut downloaded = 0;
    let mut error = None;
    for &index in indices {
        if cached[index] {
            continue;
        }
        let result = fetch(index).await;
        match &result {
            Ok(()) => {
                cached[index] = true;
                downloaded += 1;
            }
            Err(message) => error = Some(message.clone()),
        }
        send(Update::Finished(index, result));
    }
    Report {
        cached,
        downloaded,
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    #[test]
    fn offline_startup_publishes_local_fonts_and_stops_without_downloading() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let root =
            std::env::temp_dir().join(format!("torto-font-service-{}", uuid::Uuid::new_v4()));
        let events = Mutex::new(Vec::new());
        let report = runtime.block_on(run(root.clone(), false, |event| {
            events.lock().unwrap().push(match event {
                Update::Loaded(fonts) => {
                    assert!(
                        crate::fonts::catalog::preload_indices()
                            .into_iter()
                            .all(|i| !fonts[i])
                    );
                    "loaded"
                }
                Update::Stopped => "stopped",
                _ => panic!("Offline startup must not attempt a download"),
            });
        }));
        assert_eq!(*events.lock().unwrap(), vec!["loaded", "stopped"]);
        assert!(!report.ready());
        assert_eq!(report.downloaded, 0);
        assert!(report.error.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn skips_available_faces_keeps_partial_success_and_continues_after_failure() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut fonts = vec![false; catalog().fonts.len()];
        fonts[1] = true;
        let attempts = Mutex::new(Vec::new());
        let events = Mutex::new(Vec::new());
        let preload = crate::fonts::catalog::preload_indices();
        let expected_attempts: Vec<usize> = preload.iter().copied().filter(|&i| i != 1).collect();
        let expected_events: Vec<(usize, bool)> =
            expected_attempts.iter().map(|&i| (i, i != 2)).collect();
        let report = runtime.block_on(download_missing(
            fonts,
            &preload,
            &|update| {
                if let Update::Finished(index, result) = update {
                    events.lock().unwrap().push((index, result.is_ok()));
                }
            },
            |index| {
                attempts.lock().unwrap().push(index);
                async move {
                    if index == 2 {
                        Err("offline".into())
                    } else {
                        Ok(())
                    }
                }
            },
        ));
        assert_eq!(*attempts.lock().unwrap(), expected_attempts);
        assert_eq!(*events.lock().unwrap(), expected_events);
        assert_eq!(report.downloaded, (expected_attempts.len() - 1) as u32);
        assert!(report.cached[0]);
        assert!(report.cached[1]);
        assert!(!report.cached[2]);
        assert!(!report.ready());
        assert_eq!(report.error.as_deref(), Some("offline"));
        let retry = runtime.block_on(download_missing(
            report.cached.clone(),
            &preload,
            &|_| {},
            |index| {
                assert_eq!(index, 2);
                async move { Ok(()) }
            },
        ));
        assert_eq!(retry.downloaded, 1);
        assert!(retry.ready());
        assert!(retry.error.is_none());
    }
}
