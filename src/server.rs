use crate::{app::App, config::Config};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
};
use std::{
    fs,
    io::{self, BufReader},
    net::IpAddr,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, UnixListener},
    sync::watch,
    task::JoinSet,
};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig};

struct SocketPath {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Drop for SocketPath {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|stat| stat.dev() == self.dev && stat.ino() == self.ino)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

enum Listener {
    Tcp(TcpListener),
    Unix(UnixListener, SocketPath),
}

impl Listener {
    async fn bind(config: &Config) -> io::Result<Self> {
        if let Some(path) = &config.socket {
            if let Ok(metadata) = fs::symlink_metadata(path) {
                if !metadata.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "SOCKET_PATH is occupied",
                    ));
                }
                match tokio::net::UnixStream::connect(path).await {
                    Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::AddrInUse,
                            "SOCKET_PATH is in use",
                        ));
                    }
                }
                let current = fs::symlink_metadata(path)?;
                if current.dev() != metadata.dev() || current.ino() != metadata.ino() {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "SOCKET_PATH changed",
                    ));
                }
                fs::remove_file(path)?;
            }
            let listener = UnixListener::bind(path)?;
            let stat = fs::symlink_metadata(path)?;
            let guard = SocketPath {
                path: path.clone(),
                dev: stat.dev(),
                ino: stat.ino(),
            };
            fs::set_permissions(path, fs::Permissions::from_mode(0o660))?;
            Ok(Self::Unix(listener, guard))
        } else {
            TcpListener::bind((config.host.as_str(), config.port))
                .await
                .map(Self::Tcp)
        }
    }

    async fn accept(&self) -> io::Result<(Box<dyn Transport>, Option<IpAddr>)> {
        match self {
            Self::Tcp(listener) => {
                let (stream, peer) = listener.accept().await?;
                let _ = stream.set_nodelay(true);
                Ok((Box::new(stream), Some(peer.ip())))
            }
            Self::Unix(listener, _guard) => {
                let (stream, _) = listener.accept().await?;
                Ok((Box::new(stream), None))
            }
        }
    }
}

trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

fn tls(certificate: &Path, key: &Path) -> io::Result<TlsAcceptor> {
    let certs = rustls_pemfile::certs(&mut BufReader::new(
        fs::File::open(certificate).map_err(|_| io::Error::other("open TLS certificate"))?,
    ))
    .collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut BufReader::new(
        fs::File::open(key).map_err(|_| io::Error::other("open TLS private key"))?,
    ))?
    .ok_or_else(|| io::Error::other("TLS private key missing"))?;
    // The Cargo feature set selects ring explicitly for this build.
    #[allow(deprecated)]
    let provider = tokio_rustls::rustls::crypto::ring::default_provider();
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| io::Error::other("initialize TLS versions"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| io::Error::other("invalid TLS certificate or key"))?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

async fn stop_signal(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stopped| *stopped).await;
}

async fn serve(
    stream: Box<dyn Transport>,
    ip: Option<IpAddr>,
    app: Arc<App>,
    tls: Option<TlsAcceptor>,
    mut shutdown: watch::Receiver<bool>,
) {
    let encrypted = tls.is_some();
    let stream: Box<dyn Transport> = if let Some(tls) = tls {
        let accepted = tokio::select! {
            biased;
            _ = stop_signal(&mut shutdown) => return,
            result = tokio::time::timeout(Duration::from_secs(10), tls.accept(stream)) => result,
        };
        match accepted {
            Ok(Ok(stream)) => Box::new(stream),
            _ => return,
        }
    } else {
        stream
    };
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10));
    builder
        .http2()
        .timer(TokioTimer::new())
        .max_concurrent_streams(256);
    let service = hyper::service::service_fn(move |request| {
        let app = Arc::clone(&app);
        async move { Ok::<_, std::convert::Infallible>(app.handle(request, ip, encrypted).await) }
    });
    let io = TokioIo::new(stream);
    let builder = if encrypted {
        builder
    } else {
        builder.http1_only()
    };
    let connection = builder.serve_connection(io, service);
    tokio::pin!(connection);
    tokio::select! {
        biased;
        _ = stop_signal(&mut shutdown) => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
        _ = &mut connection => {}
    }
}

pub async fn run(config: Config) -> io::Result<()> {
    let tls = config
        .tls
        .as_ref()
        .map(|(cert, key)| tls(cert, key))
        .transpose()?;
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let listener = Listener::bind(&config).await?;
    let logging = config.logging;
    let app = Arc::new(App::new(config)?);
    let (sender, receiver) = watch::channel(false);
    let mut connections = JoinSet::new();
    logging.lifecycle("started");
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    loop {
        tokio::select! {
            biased;
            _ = signal.recv() => break,
            _ = &mut interrupt => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            incoming = listener.accept() => match incoming {
                Ok((stream, ip)) => {
                    connections.spawn(serve(stream, ip, app.clone(), tls.clone(), receiver.clone()));
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }
    sender.send_replace(true);
    // Drop the listening socket immediately. Keep the owned path until drain
    // completes, so a replacement can detect and recover a stale socket.
    let socket_path = match listener {
        Listener::Tcp(listener) => {
            drop(listener);
            None
        }
        Listener::Unix(listener, path) => {
            drop(listener);
            Some(path)
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(25), async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    drop(socket_path);
    result.map_err(|_| io::Error::other("shutdown deadline exceeded"))?;
    logging.lifecycle("stopped");
    Ok(())
}
