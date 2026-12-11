"""A gRPC TraceService on python-h2, an HTTP/2 stack independent of both the client under
test and grpc-core, for the interop tests of rustotel-otlp.

argv: OUT PORT OPTIONS_JSON. Records every request as <n>.bin (the gRPC-framed body) and
<n>.txt (all request headers as python-hpack decoded them, pseudo-headers included), every
accepted connection as conn-<k>, every PING acknowledgement as a line of `pings`.
Options (all optional): initial_window, conn_window, ack_chunk, ack_delay, early_status,
goaway_after, ping, big_header, settings_mid, response_hex, close_after_response, drop_request
(the number of the request whose connection is closed without an answer).
Prints "PORT <n>" once listening.
"""
import json
import socket
import struct
import sys
import threading
import time

import h2.config
import h2.connection
import h2.events
import h2.exceptions
import h2.settings

out_dir, port, options = sys.argv[1], int(sys.argv[2]), json.loads(sys.argv[3])
counter = [0, 0]
served = [0]
seen = [0]
lock = threading.Lock()


class Peer(threading.Thread):
    def __init__(self, sock):
        super().__init__(daemon=True)
        self.sock = sock
        self.conn = h2.connection.H2Connection(
            config=h2.config.H2Configuration(client_side=False, header_encoding="utf-8")
        )
        self.streams = {}
        self.pending_ack = 0

    def flush(self):
        data = self.conn.data_to_send()
        if data:
            self.sock.sendall(data)

    def run(self):
        c = self.conn
        with lock:
            open(f"{out_dir}/conn-{counter[1]}", "w").close()
            counter[1] += 1
        c.initiate_connection()
        if "initial_window" in options:
            c.update_settings({h2.settings.SettingCodes.INITIAL_WINDOW_SIZE: options["initial_window"]})
        if "conn_window" in options:
            c.increment_flow_control_window(options["conn_window"] - 65535)
        if options.get("ping"):
            c.ping(b"01234567")
        self.flush()
        try:
            while True:
                data = self.sock.recv(65535)
                if not data:
                    break
                for event in c.receive_data(data):
                    self.handle(event)
                self.flush()
        except (h2.exceptions.ProtocolError, OSError) as error:
            with lock:
                open(f"{out_dir}/error-{id(self)}.txt", "w").write(repr(error))
        finally:
            self.sock.close()

    def ack(self, event):
        chunk = options.get("ack_chunk")
        if not chunk:
            self.conn.acknowledge_received_data(event.flow_controlled_length, event.stream_id)
            return
        self.pending_ack += event.flow_controlled_length
        while self.pending_ack >= chunk:
            time.sleep(options.get("ack_delay", 0))
            self.conn.acknowledge_received_data(chunk, event.stream_id)
            self.pending_ack -= chunk
            self.flush()

    def handle(self, event):
        c = self.conn
        if isinstance(event, h2.events.RequestReceived):
            self.streams[event.stream_id] = {"headers": [[k, v] for k, v in event.headers], "body": bytearray()}
        elif isinstance(event, h2.events.DataReceived):
            stream = self.streams[event.stream_id]
            stream["body"] += event.data
            self.ack(event)
            if "settings_mid" in options and len(stream["body"]) == len(event.data):
                c.update_settings({h2.settings.SettingCodes.INITIAL_WINDOW_SIZE: options["settings_mid"]})
            if options.get("early_status") is not None and not stream.get("replied"):
                stream["replied"] = True
                c.send_headers(
                    event.stream_id,
                    [(":status", "200"), ("content-type", "application/grpc"), ("grpc-status", str(options["early_status"])), ("grpc-message", "too%20big")],
                    end_stream=True,
                )
                c.reset_stream(event.stream_id, error_code=0)
                self.record(event.stream_id)
        elif isinstance(event, h2.events.StreamEnded):
            stream = self.streams[event.stream_id]
            if not stream.get("replied"):
                stream["replied"] = True
                with lock:
                    seen[0] += 1
                    drop = options.get("drop_request") == seen[0]
                if drop:
                    self.record(event.stream_id)
                    self.sock.shutdown(socket.SHUT_RDWR)
                    return
                self.respond(event.stream_id)
                self.record(event.stream_id)
        elif isinstance(event, h2.events.PingAckReceived):
            open(f"{out_dir}/pings", "a").write("ack\n")
        elif isinstance(event, h2.events.StreamReset):
            self.streams.pop(event.stream_id, None)

    def respond(self, stream_id):
        c = self.conn
        message = bytes.fromhex(options.get("response_hex", ""))
        headers = [(":status", "200"), ("content-type", "application/grpc")]
        if options.get("big_header"):
            headers.append(("x-big", "v" * options["big_header"]))
        c.send_headers(stream_id, headers)
        c.send_data(stream_id, b"\x00" + struct.pack(">I", len(message)) + message)
        c.send_headers(stream_id, [("grpc-status", "0"), ("grpc-message", "fine")], end_stream=True)
        with lock:
            served[0] += 1
            done = served[0]
        if options.get("goaway_after") and done >= options["goaway_after"]:
            c.close_connection(last_stream_id=stream_id)
        if options.get("ping"):
            c.ping(b"76543210")
        if options.get("close_after_response"):
            self.flush()
            self.sock.shutdown(socket.SHUT_RDWR)

    def record(self, stream_id):
        stream = self.streams[stream_id]
        with lock:
            n = counter[0]
            counter[0] += 1
        open(f"{out_dir}/{n}.bin", "wb").write(bytes(stream["body"]))
        with open(f"{out_dir}/{n}.txt", "w") as f:
            f.writelines(f"header\t{k}\t{v}\n" for k, v in stream["headers"])


listener = socket.socket()
listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
listener.bind(("127.0.0.1", port))
listener.listen(16)
print(f"PORT {listener.getsockname()[1]}", flush=True)
while True:
    sock, _ = listener.accept()
    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    Peer(sock).start()
