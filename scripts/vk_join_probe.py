#!/usr/bin/env python3
"""P0 probe: which authenticated join method accepts a calls.start call?

Reads a VK user token from --token-file or VK_TOKEN. Never prints the token,
call token, session key, or join link. Creates one call via calls.start, tries
the three authenticated join methods in order, then force-finishes the call.

Usage:
    chmod 600 /tmp/opencode/vk_token
    printf '%s' 'vk1...' > /tmp/opencode/vk_token
    python3 scripts/vk_join_probe.py --token-file /tmp/opencode/vk_token
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
import uuid
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode, urlparse, urlunparse
from urllib.request import Request, urlopen

VK_API = "https://api.vk.ru/method"
VK_API_VERSION = "5.285"
VK_CALLS_VERSION = "5.199"
VK_APP_ID = "6287487"
OK_APPLICATION_KEY = "CGMMEJLGDIHBABABA"
DEFAULT_OK_API = "https://calls.okcdn.ru/fb.do"
MAX_BODY = 1 << 20


def post(url: str, fields: dict[str, str] | None = None, token: str | None = None) -> tuple[int, dict]:
    data = urlencode(fields or {}).encode()
    request = Request(url, data=data, method="POST")
    request.add_header("Accept", "application/json")
    request.add_header("Content-Type", "application/x-www-form-urlencoded")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
    try:
        with urlopen(request, timeout=20) as response:
            body = response.read(MAX_BODY)
            return response.status, json.loads(body)
    except HTTPError as error:
        body = error.read(MAX_BODY)
        try:
            return error.code, json.loads(body)
        except json.JSONDecodeError:
            return error.code, {"raw": body[:200].decode(errors="replace")}
    except Exception as error:  # noqa: BLE001 - probe reports transport failures
        return 0, {"transport_error": f"{type(error).__name__}: {error}"}


def parse_error(payload: dict) -> tuple[int | None, str | None]:
    error = payload.get("error")
    if isinstance(error, dict):
        code = error.get("error_code")
        message = error.get("error_msg") or error.get("message")
        return (int(code) if isinstance(code, (int, str)) else None), str(message) if message else None
    code = payload.get("error_code")
    if code not in (None, 0, "0"):
        return (int(code) if isinstance(code, (int, str)) else None), str(payload.get("error_msg"))
    return None, None


def redact(message: str) -> str:
    text = re.sub(r"https?://\S+", "<url>", message)
    text = re.sub(r"vk1\.[A-Za-z0-9._-]+", "<token>", text)
    text = re.sub(
        r'"(session_key|call_token|access_token|token)"\s*:\s*"[^"]*"',
        r'"\1":"<redacted>"',
        text,
    )
    text = re.sub(r"\b(session_key|call_token|access_token|token)=[^&\s]+", r"\1=<redacted>", text)
    return text[:180]


def describe(label: str, status: int, payload: dict) -> bool:
    code, message = parse_error(payload)
    if code is not None:
        print(f"{label}: VK error code={code} message={redact(message or '')}")
        return False
    turn = payload.get("turn_server")
    if isinstance(turn, dict):
        urls = turn.get("urls") or []
        print(f"{label}: OK turn_urls={len(urls) if isinstance(urls, list) else 0}")
        return True
    print(f"{label}: OK keys={sorted(payload.keys())[:8]}")
    return True


def normalize_ok_url(raw: object) -> str:
    if not isinstance(raw, str) or not raw:
        return DEFAULT_OK_API
    parsed = urlparse(raw)
    host = parsed.hostname or ""
    if parsed.scheme != "https" or not (host == "api.ok.ru" or host == "okcdn.ru" or host.endswith(".okcdn.ru")):
        return DEFAULT_OK_API
    return urlunparse(("https", parsed.netloc, "/fb.do", "", "", ""))


def read_token(args: argparse.Namespace) -> str:
    token = ""
    if args.token_file:
        try:
            token = Path(args.token_file).read_text(encoding="utf-8")
        except OSError as error:
            print(f"token file: cannot read: {error}", file=sys.stderr)
            raise SystemExit(2)
    else:
        token = os.environ.get("VK_TOKEN", "")
    token = token.strip()
    if not token:
        print("token: missing (use --token-file or VK_TOKEN)", file=sys.stderr)
        raise SystemExit(2)
    if len(token) > 4096 or any(char.isspace() for char in token):
        print("token: invalid shape (too long or contains whitespace)", file=sys.stderr)
        raise SystemExit(2)
    return token


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--token-file", default=os.environ.get("VK_TOKEN_FILE", ""))
    args = parser.parse_args()
    token = read_token(args)
    print(f"token: loaded (len={len(token)})")

    status, started = post(f"{VK_API}/calls.start?v={VK_CALLS_VERSION}", token=token)
    if not describe("calls.start", status, started):
        return 1
    call = started.get("response") or {}
    call_id = str(call.get("call_id") or "")
    join_link = str(call.get("join_link") or "")
    if not call_id or not join_link:
        print("calls.start: response has no call_id/join_link")
        return 1
    print(f"calls.start: call_id={call_id[:8]}… join_link=present")

    try:
        time.sleep(1.1)
        status, token_response = post(
            f"{VK_API}/messages.getCallToken?v={VK_API_VERSION}&client_id={VK_APP_ID}",
            {"env": "production", "access_token": token},
        )
        if not describe("messages.getCallToken", status, token_response):
            return 1
        call_token = str((token_response.get("response") or {}).get("token") or "")
        api_url = normalize_ok_url((token_response.get("response") or {}).get("api_base_url"))
        if not call_token:
            print("messages.getCallToken: empty token")
            return 1

        time.sleep(1.1)
        device_id = str(uuid.uuid4())
        session_data = json.dumps(
            {"auth_token": call_token, "version": 3, "device_id": device_id, "client_version": "1.0.1"},
            separators=(",", ":"),
        )
        status, login = post(
            api_url,
            {
                "session_data": session_data,
                "device_id": device_id,
                "verification_supported": "true",
                "verification_supported_v": "1",
                "client": "test",
                "gen_token": "true",
                "method": "auth.anonymLogin",
                "format": "JSON",
                "application_key": OK_APPLICATION_KEY,
            },
        )
        if not describe("auth.anonymLogin", status, login):
            return 1
        session_key = str(login.get("session_key") or "")
        if not session_key:
            print("auth.anonymLogin: empty session_key")
            return 1

        base_ok = {
            "format": "JSON",
            "application_key": OK_APPLICATION_KEY,
            "session_key": session_key,
        }
        results: dict[str, bool] = {}

        time.sleep(1.1)
        status, params = post(
            api_url,
            {"conversationId": call_id, "method": "vchat.getConversationParams", **base_ok},
        )
        results["getConversationParams(call_id)"] = describe(
            "vchat.getConversationParams(call_id)", status, params
        )

        time.sleep(1.1)
        status, joined = post(
            api_url,
            {
                "joinLink": join_link,
                "isVideo": "false",
                "protocolVersion": "5",
                "method": "vchat.joinConversationByLink",
                **base_ok,
            },
        )
        results["joinConversationByLink(join_link)"] = describe(
            "vchat.joinConversationByLink(join_link)", status, joined
        )

        join_hash = join_link.rstrip("/").rsplit("/", 1)[-1]
        time.sleep(1.1)
        status, joined_hash = post(
            api_url,
            {
                "joinLink": join_hash,
                "isVideo": "false",
                "protocolVersion": "5",
                "method": "vchat.joinConversationByLink",
                **base_ok,
            },
        )
        results["joinConversationByLink(hash)"] = describe(
            "vchat.joinConversationByLink(hash)", status, joined_hash
        )

        time.sleep(1.1)
        second_device_id = str(uuid.uuid4())
        second_session_data = json.dumps(
            {
                "auth_token": call_token,
                "version": 3,
                "device_id": second_device_id,
                "client_version": "1.0.1",
            },
            separators=(",", ":"),
        )
        status, second_login = post(
            api_url,
            {
                "session_data": second_session_data,
                "device_id": second_device_id,
                "verification_supported": "true",
                "verification_supported_v": "1",
                "client": "test",
                "gen_token": "true",
                "method": "auth.anonymLogin",
                "format": "JSON",
                "application_key": OK_APPLICATION_KEY,
            },
        )
        if describe("auth.anonymLogin(second cohort)", status, second_login):
            second_key = str(second_login.get("session_key") or "")
            if second_key:
                time.sleep(1.1)
                status, second_params = post(
                    api_url,
                    {
                        "conversationId": call_id,
                        "method": "vchat.getConversationParams",
                        "format": "JSON",
                        "application_key": OK_APPLICATION_KEY,
                        "session_key": second_key,
                    },
                )
                results["getConversationParams(call_id, second cohort)"] = describe(
                    "vchat.getConversationParams(call_id, second cohort)", status, second_params
                )
            else:
                results["getConversationParams(call_id, second cohort)"] = False
        else:
            results["getConversationParams(call_id, second cohort)"] = False

        time.sleep(1.1)
        conversation_id = str(uuid.uuid4())
        status, created = post(
            api_url,
            {
                "conversationId": conversation_id,
                "isVideo": "true",
                "protocolVersion": "5",
                "createJoinLink": "true",
                "payload": json.dumps(
                    {
                        "is_video": True,
                        "with_join_link": True,
                        "join_by_link": True,
                        "community_user_id": 0,
                        "caller_app_id": int(VK_APP_ID),
                    },
                    separators=(",", ":"),
                ),
                "onlyAdminCanShareMovie": "false",
                "externalIds": "",
                "method": "vchat.startConversation",
                **base_ok,
            },
        )
        results["startConversation"] = describe("vchat.startConversation", status, created)

        if results.get("startConversation"):
            time.sleep(1.1)
            status, params = post(
                api_url,
                {"conversationId": conversation_id, "method": "vchat.getConversationParams", **base_ok},
            )
            describe("vchat.getConversationParams(new conversation)", status, params)
            time.sleep(1.1)
            post(
                api_url,
                {
                    "conversationId": conversation_id,
                    "reason": "HUNGUP",
                    "method": "vchat.hangupConversation",
                    **base_ok,
                },
            )

        print("VERDICT:")
        for name, worked in results.items():
            print(f"  {'YES' if worked else 'NO '}  {name}")
        return 0 if any(results.values()) else 1
    finally:
        time.sleep(1.1)
        post(f"{VK_API}/calls.forceFinish?v={VK_CALLS_VERSION}", {"call_id": call_id}, token=token)
        print("calls.forceFinish: sent")


if __name__ == "__main__":
    raise SystemExit(main())
