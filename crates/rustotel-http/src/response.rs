// Portions derived from opentelemetry-python-contrib (Apache-2.0), modified: ported to Rust.
//! The ASGI send events that matter to the server span.

/// The `type` of an ASGI message sent by the application, as far as the stock `otel_send`
/// distinguishes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    /// `http.response.start`.
    ResponseStart,
    /// `http.response.body`.
    ResponseBody,
    /// `http.response.trailers`.
    ResponseTrailers,
    /// `websocket.send`.
    WebsocketSend,
    /// Any other type.
    Other,
}

impl MessageKind {
    /// Classifies an ASGI message `type`.
    pub fn from_type(message_type: &str) -> Self {
        match message_type {
            "http.response.start" => Self::ResponseStart,
            "http.response.body" => Self::ResponseBody,
            "http.response.trailers" => Self::ResponseTrailers,
            "websocket.send" => Self::WebsocketSend,
            _ => Self::Other,
        }
    }
}

/// The condition at the end of stock `otel_send` that ends the server span after the message
/// was sent: the last body chunk when no trailers are expected, or the last trailers chunk when
/// they are. `more_body` and `more_trailers` are the messages' flags defaulting to `false`;
/// `expecting_trailers` is the value announced by `http.response.start`.
pub fn ends_server_span(
    kind: MessageKind,
    more_body: bool,
    more_trailers: bool,
    expecting_trailers: bool,
) -> bool {
    match kind {
        MessageKind::ResponseBody => !expecting_trailers && !more_body,
        MessageKind::ResponseTrailers => expecting_trailers && !more_trailers,
        MessageKind::ResponseStart | MessageKind::WebsocketSend | MessageKind::Other => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_types_are_classified() {
        assert_eq!(
            MessageKind::from_type("http.response.start"),
            MessageKind::ResponseStart
        );
        assert_eq!(
            MessageKind::from_type("http.response.body"),
            MessageKind::ResponseBody
        );
        assert_eq!(
            MessageKind::from_type("http.response.trailers"),
            MessageKind::ResponseTrailers
        );
        assert_eq!(
            MessageKind::from_type("websocket.send"),
            MessageKind::WebsocketSend
        );
        assert_eq!(
            MessageKind::from_type("websocket.close"),
            MessageKind::Other
        );
        assert_eq!(MessageKind::from_type(""), MessageKind::Other);
    }

    #[test]
    fn truth_table_matches_the_stock_expression() {
        let kinds = [
            MessageKind::ResponseStart,
            MessageKind::ResponseBody,
            MessageKind::ResponseTrailers,
            MessageKind::WebsocketSend,
            MessageKind::Other,
        ];
        for kind in kinds {
            for bits in 0..8u8 {
                let (more_body, more_trailers, expecting) =
                    (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
                let stock = (!expecting && kind == MessageKind::ResponseBody && !more_body)
                    || (expecting && kind == MessageKind::ResponseTrailers && !more_trailers);
                assert_eq!(
                    ends_server_span(kind, more_body, more_trailers, expecting),
                    stock,
                    "{kind:?} {bits:03b}"
                );
            }
        }
    }
}
