#!/usr/bin/env python3
"""Validate the Aurora isolation probe and its optional ART/IPC tests."""

import argparse
import errno
import json
import re
from pathlib import Path


COMPANION = "io.github.denizomer10.PenguDroidIsolationCompanion"


def check(report, require_art=False, require_binder=False, require_widget=False, require_widget_start=False,
          require_widget_stream=False, require_widget_session=False):
    if report.get("schema") != 2:
        return ["expected report schema 2"]
    failures = []
    roles = {}
    for role in ("foreground", "worker", "companion"):
        entry = report.get(role)
        if not isinstance(entry, dict) or "error" in entry:
            failures.append(f"{role}: no probe result ({entry!r})")
        else:
            roles[role] = entry
    if failures:
        return failures

    def expect(value, message):
        if not value:
            failures.append(message)

    parent = roles["foreground"]
    expect(parent.get("canary_open_errno") == 0, "foreground could not open its own canary")
    expect(parent.get("inet_socket_errno") == 0, "foreground had no IPv4 positive control")
    expect(roles["worker"].get("task_id") == "IsolationWorker", "unexpected RuntimeManager task")
    expect(roles["worker"].get("canary_open_errno") == 0, "same-app worker no longer sees the canary; reassess this platform")
    child = roles["companion"]
    expect(child.get("app_id") == COMPANION, "unexpected companion application identity")
    expect(child.get("canary_open_errno") in (errno.ENOENT, errno.EACCES, errno.EPERM),
           "companion could open the private canary, or the denial was inconclusive")
    for role in ("worker", "companion"):
        entry = roles[role]
        for field in ("inet_socket_errno", "inet6_socket_errno"):
            expect(entry.get(field) in (errno.EACCES, errno.EPERM, errno.EAFNOSUPPORT, errno.EOPNOTSUPP),
                   f"{role}: {field} was not denied")
        expect(entry.get("unix_socket_errno") == 0, f"{role}: Unix socket positive control failed")
        for field in ("mount_namespace", "pid_namespace", "net_namespace"):
            expect(parent.get(field) and entry.get(field) and parent[field] != entry[field],
                   f"{role}: distinct {field} not observed")
    def check_art(art, role, markers):
        if not isinstance(art, dict):
            failures.append(f"{role}: no ART result")
            return
        expect(art.get("ok") is True and art.get("exit_code") == 0 and art.get("timeout") is False,
               f"{role} ART failed: {art.get('error', art.get('exit_code'))}")
        lines = str(art.get("log_tail", "")).splitlines()
        for marker in markers:
            expect(marker in lines, f"{role} ART: missing {marker}")

    isolation = ("ART_CANARY_DENIED", "ART_INET_SOCKET_DENIED", "ART_ISOLATION_OK")
    if require_binder or require_widget or require_widget_start or require_widget_stream or require_widget_session:
        binder = report.get("binder")
        if not isinstance(binder, dict):
            failures.append("no cross-sandbox Binder result")
        else:
            if not require_widget_start:
                expect(binder.get("ok") is True, f"IPC test failed: {binder.get('error', 'see ART logs')}")
            server = binder.get("server")
            expect(isinstance(server, dict) and server.get("authenticated_controller") is True,
                   "companion did not authenticate the bootstrap sender")
            if require_widget_start:
                expect(child.get("widget_ready") is True, "companion did not have the pinned widget fixture")
                lines = str((server or {}).get("log_tail", "")).splitlines()
                for marker in isolation + ("WIDGET_APK_ASSETS_OK", "WIDGET_NATIVE_OK", "WIDGET_ON_CREATE_ENTER",
                                           "WIDGET_ON_BIND_RETURNED", "WIDGET_FILTER_READY"):
                    expect(marker in lines, f"widget server ART: missing {marker}")
            elif require_widget_stream or require_widget_session:
                expect(child.get("widget_ready") is True, "companion did not have the pinned widget fixture")
                check_art(server, "widget stream server", isolation + (
                    "WIDGET_FILTER_READY",
                    f"WIDGET_TRANSPORT_BEFORE sendmsg_badfd_errno={errno.EBADF} ppoll_zero_errno=0",
                    f"WIDGET_TRANSPORT_AFTER sendmsg_badfd_errno={errno.ENOSYS} ppoll_zero_errno={errno.ENOSYS}",
                    "WIDGET_STREAM_QUERY_RECEIVED", "WIDGET_STREAM_LOCAL_DESCRIPTOR_OK", "WIDGET_STREAM_CALLBACK_ACK"))
                client = binder.get("client")
                check_art(client, "widget stream client", ("WIDGET_STREAM_CALLBACK_RECEIVED",
                    "WIDGET_STREAM_DESCRIPTOR=org.telegram.utils.twidget.IWidgetEngine"))
                if require_widget_session:
                    server_log = (server or {}).get("log_tail", "")
                    client_log = (client or {}).get("log_tail", "")
                    expect("WIDGET_SESSION_CREATE_OK" in server_log.splitlines(), "Telegram did not create a session")
                    expect("WIDGET_SESSION_DONE" in client_log.splitlines(), "client did not complete the session")
                    acked = re.findall(r"^WIDGET_SESSION_RECORD_ACK bytes=([0-9]+)$", server_log, re.MULTILINE)
                    received = re.findall(r"^WIDGET_SESSION_RECORD_RECEIVED bytes=([0-9]+)$", client_log, re.MULTILINE)
                    expect(len(acked) == 1 and acked == received and 0 < int(acked[0]) <= 256 * 1024,
                           "no matching engine record callback and acknowledgement")
            elif require_widget:
                expect(child.get("widget_ready") is True, "companion did not have the pinned widget fixture")
                check_art(server, "widget server", isolation + ("WIDGET_APK_ASSETS_OK", "WIDGET_NATIVE_OK",
                          "WIDGET_ON_BIND_RETURNED", "WIDGET_FILTER_READY", "WIDGET_BINDER_HANDED_OFF"))
                check_art(binder.get("client"), "widget client", ("WIDGET_RPC_CONNECTED",
                          "WIDGET_REMOTE_BINDER=org.telegram.utils.twidget.IWidgetEngine"))
            else:
                check_art(server, "Binder server", isolation + ("BINDER_SERVER_RECEIVED_PIPE_AND_CALLED_BACK",
                                                                 "BINDER_SERVER_STOPPED"))
                check_art(binder.get("client"), "Binder client", ("BINDER_REPLY_CALLBACK_FD_OK", "BINDER_DEATH_OK"))
    elif require_art:
        check_art(child.get("art"), "companion", isolation)
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--require-art", action="store_true", help="also require the bundled ART/D8 smoke test")
    rpc = parser.add_mutually_exclusive_group()
    rpc.add_argument("--require-binder", action="store_true", help="require cross-sandbox Binder RPC and isolation")
    rpc.add_argument("--require-widget", action="store_true", help="require the original WidgetEngineService over Binder RPC")
    rpc.add_argument("--require-widget-start", action="store_true", help="require local onBind/filter, not remote Binder handoff")
    rpc.add_argument("--require-widget-stream", action="store_true", help="require post-filter Unix stream shim")
    rpc.add_argument("--require-widget-session", action="store_true", help="require a real Telegram session and record callback")
    args = parser.parse_args()
    failures = check(json.loads(args.report.read_text(encoding="utf-8")), args.require_art, args.require_binder,
                     args.require_widget, args.require_widget_start, args.require_widget_stream, args.require_widget_session)
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}")
        return 1
    print("PASS: IPC to both processes; companion denied private canary and IPv4/IPv6 sockets")
    if (args.require_art or args.require_binder or args.require_widget or args.require_widget_start
            or args.require_widget_stream or args.require_widget_session):
        print("PASS: companion ART executed the fixed DEX; file and IP socket denied in Java")
    if args.require_binder:
        print("PASS: authenticated Binder RPC, callback, synthetic FD and death notification")
    if args.require_widget:
        print("PASS: original WidgetEngineService, filter ready, remote IWidgetEngine Binder")
    if args.require_widget_start:
        print("PASS: original WidgetEngineService returned a local Binder with its filter active (remote handoff not checked)")
    if args.require_widget_stream or args.require_widget_session:
        print("PASS: post-filter Unix stream carried the widget descriptor query and a synthetic synchronous callback")
    if args.require_widget_session:
        print("PASS: Telegram created an HTML widget session and the shim relayed its display list callback metadata")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
