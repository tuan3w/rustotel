"""A grpcio OTLP TraceService server for the interop tests of rustotel-otlp.

Records every request under OUT as <n>.bin (the request bytes as received) and <n>.json
(span names, metadata). Behaviour comes from JSON lines on stdin:
  {"queue": {...}}    behaviour of the next request (FIFO)
  {"default": {...}}  behaviour of requests when the queue is empty
  {"stop": grace}     server.stop(grace)
A behaviour: code, message, sleep, retry_ms, retry_via (trailer|details|both), partial.
Prints "PORT <n>" once listening.
"""
import collections
import json
import sys
import threading
import time
from concurrent import futures

import grpc
from google.protobuf import any_pb2, duration_pb2
from google.rpc import error_details_pb2, status_pb2
from grpc_status import rpc_status
from opentelemetry.proto.collector.trace.v1 import trace_service_pb2 as pb

out_dir, port = sys.argv[1], int(sys.argv[2])
max_recv = int(sys.argv[3]) if len(sys.argv) > 3 else 64 << 20
queue = collections.deque()
default = {}
lock = threading.Lock()
counter = [0]


def span_names(request):
    return [
        s.name
        for rs in request.resource_spans
        for ss in rs.scope_spans
        for s in ss.spans
    ]


def export(request_bytes, context):
    with lock:
        n = counter[0]
        counter[0] += 1
        behaviour = queue.popleft() if queue else default
    request = pb.ExportTraceServiceRequest.FromString(request_bytes)
    metadata = [(k, v if isinstance(v, str) else v.hex()) for k, v in context.invocation_metadata()]
    with open(f"{out_dir}/{n}.bin", "wb") as f:
        f.write(request_bytes)
    with open(f"{out_dir}/{n}.txt", "w") as f:
        f.writelines(f"span\t{name}\n" for name in span_names(request))
        f.writelines(f"meta\t{k}\t{v}\n" for k, v in metadata)
        f.write(f"remaining\t{context.time_remaining()}\n")
        f.write(f"peer\t{context.peer()}\n")
    if behaviour.get("sleep"):
        time.sleep(behaviour["sleep"])
    code = behaviour.get("code", "OK")
    if code != "OK":
        message = behaviour.get("message", "scripted failure")
        retry_ms = behaviour.get("retry_ms")
        via = behaviour.get("retry_via", "trailer")
        retry = None
        if retry_ms is not None:
            retry = error_details_pb2.RetryInfo(
                retry_delay=duration_pb2.Duration(seconds=retry_ms // 1000, nanos=(retry_ms % 1000) * 1_000_000)
            )
            if via in ("trailer", "both"):
                context.set_trailing_metadata((("google.rpc.retryinfo-bin", retry.SerializeToString()),))
        status_code = getattr(grpc.StatusCode, code)
        if retry is not None and via in ("details", "both"):
            detail = any_pb2.Any()
            detail.Pack(retry)
            status = status_pb2.Status(code=status_code.value[0], message=message, details=[detail])
            context.abort_with_status(rpc_status.to_status(status))
        context.abort(status_code, message)
    response = pb.ExportTraceServiceResponse()
    partial = behaviour.get("partial")
    if partial:
        response.partial_success.rejected_spans = partial["rejected"]
        response.partial_success.error_message = partial.get("message", "")
    return response.SerializeToString()


handler = grpc.method_handlers_generic_handler(
    "opentelemetry.proto.collector.trace.v1.TraceService",
    {"Export": grpc.unary_unary_rpc_method_handler(export)},
)
server = grpc.server(
    futures.ThreadPoolExecutor(max_workers=8),
    options=[("grpc.max_receive_message_length", max_recv)],
)
server.add_generic_rpc_handlers((handler,))
bound = server.add_insecure_port(f"127.0.0.1:{port}")
server.start()
print(f"PORT {bound}", flush=True)

for line in sys.stdin:
    command = json.loads(line)
    if "queue" in command:
        queue.append(command["queue"])
    elif "default" in command:
        default = command["default"]
    elif "stop" in command:
        server.stop(command["stop"]).wait()
        print("STOPPED", flush=True)
        break
