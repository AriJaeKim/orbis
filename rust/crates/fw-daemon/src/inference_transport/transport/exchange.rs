impl ChatTransport for LoopbackHttpTransport {
    fn forbids_cross_origin_redirects(&self) -> bool {
        true
    }

    fn validates_resolved_peer_addresses(&self) -> bool {
        true
    }

    fn post_chat_completions(
        &self,
        request: &ChatTransportRequest,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        self.post_cancellable(request, &|| false)
    }

    fn post_cancellable(
        &self,
        request: &ChatTransportRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        self.post_with_handoff(request, cancelled, &mut || {})
    }

    fn post_with_handoff(
        &self,
        request: &ChatTransportRequest,
        cancelled: &dyn Fn() -> bool,
        handoff: &mut dyn FnMut(),
    ) -> Result<ChatTransportResponse, NativeHarnessError> {
        let socket = self.connect_loopback(
            &request.endpoint,
            request.deadline,
            request.authorization_bearer.as_ref(),
        )?;
        let mut stream = CancellableSocket {
            socket,
            cancelled,
            handoff: Some(handoff),
        };
        let wire_request = encode_http_request(request)?;

        let write_deadline = (Instant::now() + self.config.write_timeout).min(request.deadline);
        write_all_with_deadline(
            &mut stream,
            &wire_request,
            write_deadline,
            request.authorization_bearer.as_ref(),
        )?;

        let read_deadline = (Instant::now() + self.config.read_timeout).min(request.deadline);
        read_http_response(
            &mut stream,
            self.config
                .max_response_bytes
                .min(request.max_response_bytes.max(1)),
            read_deadline,
            request.authorization_bearer.as_ref(),
        )
    }
}

/// Read `/health` from an already connected loopback socket with the same
/// framing, response size and deadline checks as native chat requests.
pub(crate) fn read_loopback_health(
    stream: &mut TcpStream,
    address: SocketAddr,
    deadline: Instant,
    max_response_bytes: usize,
) -> Result<ChatTransportResponse, NativeHarnessError> {
    let request = format!("GET /health HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    write_all_with_deadline(stream, request.as_bytes(), deadline, None)?;
    read_http_response(stream, max_response_bytes, deadline, None)
}
