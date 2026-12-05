use crate::core::channel::{ChannelReceiver, ChannelSender, Reply};
use crate::core::stream::media_type::{MediaType, MediaTypeFactory};
use crate::core::stream::range::Range;
use crate::core::stream::{Error, Result, StreamEvent, StreamState, StreamingResource};
use crate::core::utils::network::local_ip_addr;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{
    ACCEPT_RANGES, CONNECTION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE, USER_AGENT,
};
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, head};
use axum::{http, Router};
use fx_callback::{Callback, MultiThreadedCallback, Subscription};
use itertools::Itertools;
use log::{debug, error, info, trace, warn};
use std::collections::HashMap;
use std::fmt::Debug;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use std::{io, result};
use tokio::net::TcpListener;
use tokio::{select, time};
use tokio_util::sync::CancellationToken;
use url::Url;

const SERVER_PROTOCOL: &str = "http";
const SERVER_VIDEO_PATH: &str = "video";
const USER_AGENT_JAVA: &str = "Java";
const ACCEPT_RANGES_TYPE: &str = "bytes";
const CONNECTION_TYPE: &str = "Keep-Alive";
const HEADER_DLNA_TRANSFER_MODE: &str = "transferMode.dlna.org";
const HEADER_DLNA_REAL_TIME_INFO: &str = "realTimeInfo.dlna.org";
const HEADER_DLNA_CONTENT_FEATURES: &str = "contentFeatures.dlna.org";
const DLNA_TRANSFER_MODE_TYPE: &str = "Streaming";
const DLNA_REAL_TIME_TYPE: &str = "DLNA.ORG_TLAG=*";
const DLNA_CONTENT_FEATURES: &str =
    "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01100000000000000000000000000000";
const PLAIN_TEXT_TYPE: &str = "text/plain";
const TICK_INTERVAL: Duration = Duration::from_secs(3);

/// The information about a video stream that has been started on the server.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerStream {
    /// The url to access the video stream.
    pub url: Url,
    /// The filename that is being streamed.
    pub filename: String,
}

impl ServerStream {
    /// Returns the url to access the video stream.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Returns the filename that is being streamed.
    pub fn filename(&self) -> &str {
        &self.filename
    }
}

/// The events that can be emitted by the [FXStreamServer].
#[derive(Debug, Clone)]
pub enum StreamServerEvent {
    /// Invoked when a new stream has been started.
    StreamStarted(ServerStream),
    /// Invoked when a stream has been stopped.
    StreamStopped(String),
}

/// The server stream handling incoming video requests.
#[derive(Debug, Clone)]
pub struct StreamServer {
    command_sender: ChannelSender<StreamServerCommand>,
    callbacks: MultiThreadedCallback<StreamServerEvent>,
    counter: Arc<()>,
    cancellation_token: CancellationToken,
}

impl StreamServer {
    /// Create a new streaming server instance on a random port.
    /// The port will be assigned by the OS.
    pub async fn new() -> Result<Self> {
        Self::with_port(0).await
    }

    /// Try to create a new streaming server instance on the specified port.
    /// If the port is already in use, an error will be returned.
    pub async fn with_port(port: u16) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await?;
        let addr = (local_ip_addr(), listener.local_addr()?.port()).into();
        let (command_sender, receiver) = channel!(128);
        let mut context = StreamServerContext {
            addr,
            streams: Default::default(),
            media_type_factory: Default::default(),
            callbacks: MultiThreadedCallback::new(),
            cancellation_token: Default::default(),
        };
        let callbacks = context.callbacks.clone();
        let cancellation_token = context.cancellation_token.clone();
        let server = Self {
            command_sender,
            callbacks,
            counter: Arc::new(()),
            cancellation_token,
        };

        // start a new router task
        let state_instance = server.clone();
        let state_cancellation_token = server.cancellation_token.clone();
        tokio::spawn(async move {
            let router = Router::new()
                .route("/video/{filename}", get(Self::do_get_video))
                .route("/video/{filename}", head(Self::do_head_video))
                .with_state(state_instance);

            if let Err(e) = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(state_cancellation_token.cancelled_owned())
            .await
            {
                error!("Failed to start stream server, {}", e);
            }
        });

        // start a new context task
        tokio::spawn(async move {
            context.run(receiver).await;
        });

        Ok(server)
    }

    /// Start a new stream for the given resource.
    ///
    /// If the [StreamingResource::filename] is already present within the stream server, the error [Error::AlreadyExists] will be returned.
    pub async fn start_stream<T>(&self, resource: T) -> Result<ServerStream>
    where
        T: StreamingResource + Send + 'static,
    {
        self.command_sender
            .send(|tx| StreamServerCommand::StartStream {
                resource: Arc::new(resource),
                response: tx,
            })
            .await
            .await
    }

    /// Stop streaming a resource for the given filename.
    /// This is effectively a no-op when the filename is not found within the streaming resources of the server.
    pub async fn stop_stream(&self, filename: &str) {
        let _ = self
            .command_sender
            .send(|tx| StreamServerCommand::StopStream {
                filename: filename.to_string(),
                response: tx,
            })
            .await
            .await;
    }

    /// Returns the stream url for the given video filename.
    pub async fn stream_url(&self, filename: &str) -> Result<Url> {
        self.command_sender
            .send(|tx| StreamServerCommand::StreamUrl {
                filename: filename.to_string(),
                response: tx,
            })
            .await
            .await
    }

    /// Returns the state of the stream for the given filename.
    pub async fn state(&self, filename: &str) -> Result<StreamState> {
        self.command_sender
            .send(|tx| StreamServerCommand::StreamState {
                filename: filename.to_string(),
                response: tx,
            })
            .await
            .await
    }

    /// Subscribe to the stream events for the given filename.
    /// It returns the subscription if the filename is found within the streaming resources of the server.
    pub async fn subscribe_stream(&self, filename: &str) -> Result<Subscription<StreamEvent>> {
        self.command_sender
            .send(|tx| StreamServerCommand::SubscribeStream {
                filename: filename.to_string(),
                response: tx,
            })
            .await
            .await
    }

    async fn do_get_video(
        State(state): State<StreamServer>,
        Path(filename): Path<String>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        match percent_encoding::percent_decode(filename.as_bytes()).decode_utf8() {
            Err(_) => (StatusCode::BAD_REQUEST, Body::empty()).into_response(),
            Ok(filename) => state.handle_video_request(&*filename, headers).await,
        }
    }

    /// Returns the stream resource for the given filename.
    async fn stream(&self, filename: &str) -> Option<Arc<dyn StreamingResource>> {
        self.command_sender
            .send(|tx| StreamServerCommand::Stream {
                filename: filename.to_string(),
                response: tx,
            })
            .await
            .await
            .unwrap_or(None)
    }

    async fn handle_video_request(&self, filename: &str, headers: HeaderMap) -> Response<Body> {
        match self.stream(filename).await {
            None => {
                warn!("Torrent stream not found for {}", filename);
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::empty())
                    .unwrap_or_else(Self::handle_internal_error)
            }
            Some(streaming_resource) => {
                let range = Self::extract_range(&headers);
                trace!(
                    "Handling video stream request for {} with range {}",
                    filename,
                    range
                        .as_ref()
                        .map(|e| e.to_string())
                        .or_else(|| Some("unknown".to_string()))
                        .unwrap_or_default()
                );
                let stream = match range {
                    None => streaming_resource.stream().await,
                    Some(e) => streaming_resource.stream_range(e.start, e.end).await,
                };

                match stream {
                    Ok(stream) => {
                        let agent = headers.get(USER_AGENT);
                        let video_length = stream.resource_len();
                        let content_range = stream.content_range().to_string();
                        let mut status = StatusCode::PARTIAL_CONTENT;
                        let media_type = match self.stream_media_type(filename).await {
                            Ok(value) => value,
                            Err(value) => return value,
                        };

                        if stream.range().end as u64 > video_length {
                            return Self::request_not_satisfiable_response();
                        }

                        match agent {
                            None => {}
                            Some(agent) => {
                                Self::handle_user_agent(agent, &mut status, filename);
                            }
                        }

                        Response::builder()
                            .status(status)
                            .header(ACCEPT_RANGES, ACCEPT_RANGES_TYPE)
                            .header(HEADER_DLNA_TRANSFER_MODE, DLNA_TRANSFER_MODE_TYPE)
                            .header(HEADER_DLNA_REAL_TIME_INFO, DLNA_REAL_TIME_TYPE)
                            .header(HEADER_DLNA_CONTENT_FEATURES, DLNA_CONTENT_FEATURES)
                            .header(CONTENT_RANGE, &content_range)
                            .header(RANGE, &content_range)
                            .header(CONTENT_LENGTH, stream.range().len())
                            .header(CONNECTION, CONNECTION_TYPE)
                            .header(CONTENT_TYPE, media_type)
                            .body(Body::from_stream(Box::pin(stream)))
                            .unwrap_or_else(Self::handle_internal_error)
                    }
                    Err(e) => {
                        error!("Failed to start stream for {}, {}", filename, e);
                        Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Body::empty())
                            .unwrap_or_else(Self::handle_internal_error)
                    }
                }
            }
        }
    }

    async fn stream_media_type(&self, filename: &str) -> result::Result<MediaType, Response<Body>> {
        match self
            .command_sender
            .send(|tx| StreamServerCommand::MediaType {
                filename: filename.to_string(),
                response: tx,
            })
            .await
            .await
        {
            Ok(media_type) => Ok(media_type),
            Err(e) => {
                debug!("Failed to retrieve media type, {}", e);
                Err(Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .body(Body::empty())
                    .unwrap_or_else(Self::handle_internal_error))
            }
        }
    }

    async fn do_head_video(
        State(state): State<StreamServer>,
        Path(filename): Path<String>,
    ) -> impl IntoResponse {
        match percent_encoding::percent_decode(filename.as_bytes()).decode_utf8() {
            Err(_) => (StatusCode::BAD_REQUEST, Body::empty()).into_response(),
            Ok(filename) => state.handle_video_metadata_request(&*filename).await,
        }
    }

    async fn handle_video_metadata_request(&self, filename: &str) -> Response<Body> {
        trace!("Handling video request for {}", filename);
        match self.stream(filename).await {
            None => {
                warn!("Failed to find metadata of stream {}", filename);
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::empty())
                    .unwrap_or_else(Self::handle_internal_error)
            }
            Some(torrent_stream) => match torrent_stream.stream().await {
                Ok(stream) => {
                    let content_range = stream.content_range();
                    let media_type = match self.stream_media_type(filename).await {
                        Ok(value) => value,
                        Err(value) => return value,
                    };

                    Response::builder()
                        .status(StatusCode::OK)
                        .header(ACCEPT_RANGES, ACCEPT_RANGES_TYPE)
                        .header(HEADER_DLNA_TRANSFER_MODE, DLNA_TRANSFER_MODE_TYPE)
                        .header(CONTENT_RANGE, &content_range)
                        .header(CONTENT_LENGTH, stream.range().len())
                        .header(RANGE, &content_range)
                        .header(CONTENT_TYPE, media_type.to_string())
                        .body(Body::empty())
                        .unwrap_or_else(Self::handle_internal_error)
                }
                Err(e) => {
                    error!("Failed to start metadata of stream {}, {}", filename, e);
                    Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Body::empty())
                        .unwrap_or_else(Self::handle_internal_error)
                }
            },
        }
    }

    /// Try to extract the range header from the given headers.
    /// If the header is not present or invalid, `None` will be returned.
    fn extract_range(headers: &HeaderMap) -> Option<Range> {
        match headers.get(RANGE) {
            None => None,
            Some(value) => match Range::parse(value.to_str().expect("Expected a value string")) {
                Ok(e) => Some(e.first().unwrap().clone()),
                Err(e) => {
                    error!("Range header is invalid, {}", e);
                    None
                }
            },
        }
    }

    /// Returns the response for when the requested [Range] couldn't be satisfied.
    /// This is used mostly when the requested range is out of bounds for the streaming resource.
    fn request_not_satisfiable_response() -> Response<Body> {
        Response::builder()
            .status(StatusCode::from_u16(416).unwrap())
            .header(CONTENT_TYPE, PLAIN_TEXT_TYPE)
            .body(Body::empty())
            .unwrap_or_else(Self::handle_internal_error)
    }

    /// Returns the response for an internal error that occurred while handling a request.
    /// This will return a 500 status code with an empty body.
    fn handle_internal_error(err: http::Error) -> Response<Body> {
        error!("Stream server request failed, {}", err);
        (StatusCode::INTERNAL_SERVER_ERROR, Body::empty()).into_response()
    }

    /// Handle the status of the video being served based on the user agent.
    fn handle_user_agent(agent: &HeaderValue, status: &mut StatusCode, filename: &str) {
        match agent.to_str() {
            Ok(e) => {
                if e == USER_AGENT_JAVA {
                    *status = StatusCode::OK;
                    debug!(
                        "Detected {} user agent, using status {} instead",
                        USER_AGENT_JAVA, &status
                    );
                }
            }
            Err(_) => warn!("User agent value is invalid for {}", filename),
        }
    }
}

impl Callback<StreamServerEvent> for StreamServer {
    fn subscribe(&self) -> Subscription<StreamServerEvent> {
        self.callbacks.subscribe()
    }
}

impl Drop for StreamServer {
    fn drop(&mut self) {
        if Arc::strong_count(&self.counter) == 1 {
            self.cancellation_token.cancel();
        }
    }
}

#[derive(Debug)]
enum StreamServerCommand {
    Stream {
        filename: String,
        response: Reply<Option<Arc<dyn StreamingResource>>>,
    },
    StartStream {
        resource: Arc<dyn StreamingResource>,
        response: Reply<Result<ServerStream>>,
    },
    StopStream {
        filename: String,
        response: Reply<()>,
    },
    SubscribeStream {
        filename: String,
        response: Reply<Result<Subscription<StreamEvent>>>,
    },
    StreamState {
        filename: String,
        response: Reply<Result<StreamState>>,
    },
    StreamUrl {
        filename: String,
        response: Reply<Result<Url>>,
    },
    MediaType {
        filename: String,
        response: Reply<MediaType>,
    },
}

#[derive(Debug)]
struct StreamServerContext {
    addr: SocketAddr,
    streams: HashMap<String, Arc<dyn StreamingResource>>,
    media_type_factory: MediaTypeFactory,
    callbacks: MultiThreadedCallback<StreamServerEvent>,
    cancellation_token: CancellationToken,
}

impl StreamServerContext {
    /// Run the main loop of the stream server.
    async fn run(&mut self, mut command_receiver: ChannelReceiver<StreamServerCommand>) {
        let mut interval = time::interval(TICK_INTERVAL);
        loop {
            select! {
                _ = self.cancellation_token.cancelled() => break,
                command = command_receiver.recv() => match command {
                    Some(command) => self.on_command(command).await,
                    None => break,
                },
                _ = interval.tick() => self.on_tick().await,
            }
        }
        debug!("Stream server context main loop ended");
        self.cancellation_token.cancel();
    }

    async fn on_command(&mut self, command: StreamServerCommand) {
        match command {
            StreamServerCommand::Stream { filename, response } => {
                response.send(self.streams.get(&filename).cloned());
            }
            StreamServerCommand::StartStream { resource, response } => {
                response.send(self.start_stream(resource).await)
            }
            StreamServerCommand::StopStream { filename, response } => {
                response.send(self.stop_stream(&filename).await)
            }
            StreamServerCommand::SubscribeStream { filename, response } => response.send(
                self.streams
                    .get(&filename)
                    .map(|stream| stream.subscribe())
                    .ok_or(Error::NotFound(filename)),
            ),
            StreamServerCommand::StreamState { filename, response } => {
                match self.streams.get(&filename) {
                    Some(stream) => response.send(Ok(stream.state().await)),
                    None => response.send(Err(Error::NotFound(filename))),
                }
            }
            StreamServerCommand::StreamUrl { filename, response } => {
                match self.streams.get(&filename) {
                    Some(_) => response.send(self.build_url(&filename)),
                    None => response.send(Err(Error::NotFound(filename))),
                }
            }
            StreamServerCommand::MediaType { filename, response } => {
                response.send(self.media_type(&filename))
            }
        }
    }

    async fn on_tick(&mut self) {
        let stopped_streams = futures::future::join_all(
            self.streams
                .values()
                .map(|stream| async { (stream.filename().to_string(), stream.state().await) }),
        )
        .await
        .into_iter()
        .filter_map(|(filename, state)| {
            if state == StreamState::Stopped {
                Some(filename)
            } else {
                None
            }
        })
        .collect_vec();

        for filename in stopped_streams {
            self.stop_stream(&filename).await;
        }
    }

    async fn start_stream(&mut self, resource: Arc<dyn StreamingResource>) -> Result<ServerStream> {
        let filename = resource.filename().to_string();
        if self.streams.contains_key(&filename) {
            resource.stop().await;
            return Err(Error::AlreadyExists(filename));
        }

        let url = self.build_url(&filename)?;

        debug!("Stream server added {}", filename);
        self.streams.insert(filename.clone(), resource);

        info!("Streaming {} on {}", &filename, &url);
        let stream = ServerStream { url, filename };
        self.invoke_event(StreamServerEvent::StreamStarted(stream.clone()));
        Ok(stream)
    }

    async fn stop_stream(&mut self, filename: &str) {
        let stream = match self.streams.remove(filename) {
            None => return,
            Some(e) => e,
        };

        stream.stop().await;
        self.invoke_event(StreamServerEvent::StreamStopped(filename.to_string()));
    }

    /// Return the "guessed" media type for the given filename.
    fn media_type(&self, filename: &str) -> MediaType {
        self.media_type_factory
            .media_type(&filename)
            .unwrap_or_else(|e| {
                warn!("Unable to parse media type, {}", e);
                MediaType::octet_stream()
            })
    }

    /// Build a stream url on which the stream can be reached for the given filename.
    /// The filename should consist out of a valid name with video extension.
    /// This is done as some media players might use the url to determine the video format.
    fn build_url(&self, filename: &str) -> Result<Url> {
        let host = format!("{}://{}", SERVER_PROTOCOL, self.addr);
        let path = format!("{}/{}", SERVER_VIDEO_PATH, Self::url_encode(filename));
        let url = Url::parse(host.as_str())
            .map_err(|e| Error::Io(io::Error::new(io::ErrorKind::InvalidInput, e.to_string())))?;

        url.join(path.as_str())
            .map_err(|e| Error::Io(io::Error::new(io::ErrorKind::InvalidInput, e.to_string())))
    }

    /// Invoke the given event on the callback thread.
    fn invoke_event(&self, event: StreamServerEvent) {
        self.callbacks.invoke(event);
    }

    /// Encode the given filename to be compatible with the url specification.
    fn url_encode(filename: &str) -> String {
        url::form_urlencoded::byte_serialize(filename.as_bytes()).collect::<String>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::Client;

    mod metadata {
        use super::*;
        use crate::core::stream::file_stream::FileStreamingResource;
        use crate::core::stream::tests::MockStreamingResource;
        use crate::testing::copy_test_file;
        use std::path::PathBuf;

        #[tokio::test]
        async fn test_metadata() {
            init_logger!();
            let filename = "large-[123].txt";
            let temp_dir = tempfile::tempdir().unwrap();
            let temp_path = temp_dir.path().to_str().unwrap();
            let filepath = copy_test_file(temp_path, filename, None);
            let client = Client::builder()
                .build()
                .expect("Client should have been created");
            let server = StreamServer::new().await.unwrap();
            let streaming_resource = FileStreamingResource::new(PathBuf::from(filepath)).unwrap();

            let stream = server
                .start_stream(streaming_resource)
                .await
                .expect("expected the torrent stream to have started");

            assert_eq!("/video/large-%5B123%5D.txt", stream.url().path());
            let result = async {
                let response = client
                    .head(stream.url().clone())
                    .send()
                    .await
                    .expect("expected a valid response");

                if response.status().is_success() {
                    response.headers().clone()
                } else {
                    panic!(
                        "invalid response received with status {}",
                        response.status().as_u16()
                    )
                }
            }
            .await;

            assert_eq!(
                ACCEPT_RANGES_TYPE,
                result
                    .get(ACCEPT_RANGES.as_str())
                    .unwrap()
                    .to_str()
                    .unwrap()
            );
            assert_eq!(
                "text/plain",
                result.get(CONTENT_TYPE.as_str()).unwrap().to_str().unwrap()
            );
        }

        #[tokio::test]
        async fn test_metadata_not_found() {
            init_logger!();
            let client = Client::builder()
                .build()
                .expect("Client should have been created");
            let server = StreamServer::new().await.unwrap();

            // retrieve the stream url
            let filename = "foo.mp4";
            let mut stream = MockStreamingResource::new();
            stream.expect_filename().return_const(filename.to_string());
            stream.expect_state().return_const(StreamState::Streaming);
            server.start_stream(stream).await.unwrap();
            let mut stream_url = server
                .stream_url(filename)
                .await
                .map(|url| url.to_string())
                .unwrap();

            // modify the url to a file is not being streamed
            stream_url = stream_url.replace("foo.mp4", "bar.mp4");
            let result = async {
                let response = client
                    .head(stream_url)
                    .send()
                    .await
                    .expect("expected a valid response");

                response.status()
            }
            .await;

            assert_eq!(StatusCode::NOT_FOUND, result)
        }
    }

    mod video {
        use super::*;
        use crate::core::stream::tests::MockStreamingResource;
        use crate::core::stream::FileStreamingResource;
        use crate::testing::{copy_test_file, read_test_file_to_string};
        use std::path::PathBuf;

        #[tokio::test]
        async fn test_stream_not_found() {
            init_logger!();
            let client = Client::builder().build().unwrap();
            let server = StreamServer::new().await.unwrap();

            // retrieve the stream url
            let filename = "foo.mp4";
            let mut stream = MockStreamingResource::new();
            stream.expect_filename().return_const(filename.to_string());
            stream.expect_state().return_const(StreamState::Streaming);
            server.start_stream(stream).await.unwrap();
            let mut stream_url = server
                .stream_url(filename)
                .await
                .map(|url| url.to_string())
                .unwrap();

            // modify the url to a file is not being streamed
            stream_url = stream_url.replace("foo.mp4", "bar.mp4");
            let result = async {
                let response = client.get(stream_url).send().await.unwrap();
                response.status()
            }
            .await;

            assert_eq!(StatusCode::NOT_FOUND, result);
        }

        #[tokio::test]
        async fn test_stream_video() {
            init_logger!();
            let filename = "large-[123].txt";
            let temp_dir = tempfile::tempdir().unwrap();
            let temp_path = temp_dir.path().to_str().unwrap();
            let filepath = copy_test_file(temp_path, filename, None);
            let client = Client::builder().build().unwrap();
            let server = StreamServer::new().await.unwrap();
            let resource = FileStreamingResource::new(PathBuf::from(filepath)).unwrap();
            let expected_result = read_test_file_to_string(filename).replace("\r\n", "\n");

            // start the stream for the video
            let stream = server.start_stream(resource).await.unwrap();

            // retrieve the stream data
            let result = async {
                let response = client
                    .get(stream.url().clone())
                    .header(RANGE.as_str(), "bytes=0-50000")
                    .send()
                    .await
                    .expect("expected a valid response");

                if response.status().is_success() {
                    response.text().await.unwrap()
                } else {
                    assert!(
                        false,
                        "invalid response received with status {}",
                        response.status().as_u16()
                    );
                    return String::new();
                }
            }
            .await;

            assert_eq!(expected_result, result.replace("\r\n", "\n"))
        }
    }

    mod start_stream {
        use super::*;
        use crate::core::stream::tests::MockStreamingResource;

        #[tokio::test]
        async fn test_already_exists() {
            init_logger!();
            let filename = "FooBar.mkv";
            let server = StreamServer::new().await.unwrap();
            let mut existing_resource = create_resource(filename);
            existing_resource.expect_stop().times(0);
            server
                .start_stream(existing_resource)
                .await
                .expect("expected the stream to have started");
            let mut duplicate_resource = create_resource(filename);
            duplicate_resource.expect_stop().times(1).return_const(());

            let result = server.start_stream(duplicate_resource).await;

            assert_eq!(Err(Error::AlreadyExists(filename.to_string())), result);
            assert_eq!(
                Ok(StreamState::Streaming),
                server.state(filename).await,
                "expected the existing stream to still be present"
            );
        }

        fn create_resource(filename: &str) -> MockStreamingResource {
            let mut resource = MockStreamingResource::new();
            resource
                .expect_filename()
                .return_const(filename.to_string());
            resource.expect_state().return_const(StreamState::Streaming);
            resource
        }
    }

    mod stop_stream {
        use super::*;
        use crate::core::stream::tests::MockStreamingResource;
        use crate::recv_timeout;
        use std::time::Duration;
        use tokio::sync::mpsc::unbounded_channel;

        #[tokio::test]
        async fn test_stop_stream() {
            init_logger!();
            let filename = "FooBar.mkv";
            let (tx, mut rx) = unbounded_channel();
            let mut resource = MockStreamingResource::new();
            resource
                .expect_filename()
                .return_const(filename.to_string());
            resource.expect_stop().times(1).returning(move || {
                let _ = tx.send(());
            });
            resource.expect_state().return_const(StreamState::Streaming);
            let server = StreamServer::new().await.unwrap();

            // subscribe to the server events
            let mut receiver = server.subscribe();

            // start the stream
            let result = server.start_stream(resource).await;
            assert!(result.is_ok(), "expected Ok, but got {:?}", result);
            let event = timeout!(receiver.recv(), Duration::from_millis(250)).unwrap();
            match &*event {
                StreamServerEvent::StreamStarted(stream) => {
                    assert_eq!(
                        filename, stream.filename,
                        "expected the stream to have been started"
                    );
                }
                _ => assert!(
                    false,
                    "expected StreamServerEvent::StreamStopped, but got {:?}",
                    event
                ),
            }

            // stop the stream
            server.stop_stream(filename).await;
            let event = timeout!(receiver.recv(), Duration::from_millis(250)).unwrap();
            match &*event {
                StreamServerEvent::StreamStopped(result) => {
                    assert_eq!(filename, result, "expected the stream to have been stopped");
                }
                _ => assert!(
                    false,
                    "expected StreamServerEvent::StreamStopped, but got {:?}",
                    event
                ),
            }

            // verify that the underlying resource was stopped
            let _ = recv_timeout!(
                &mut rx,
                Duration::from_millis(250),
                "expected stop to have been called on the streaming resource"
            );
        }
    }
}
