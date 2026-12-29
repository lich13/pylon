"""In-place edits through the public RPC and the real delivery lane."""
import json
import sqlite3

from test_gateway_contract import (
    Gateway, assert_rpc_rejected, event_status, open_context, rpc, rpc_value,
    seed_home, telegram, wait_for, workdir,
)
from test_gateway_retention import retained


def test_edits_change_only_the_named_delivery_of_the_same_module_and_bot(workdir, telegram):
    home = workdir / "home"
    seed_home(home, telegram, [("bot_one", "101"), ("bot_peer", "101")], [
        {"id": "alpha", "topic": "topic_alpha", "job_id": "job_alpha"},
        {"id": "beta", "topic": "topic_beta", "job_id": "job_beta"},
    ], {"topic_alpha": "bot_one", "topic_beta": "bot_one", "topic_peer": "bot_peer"})

    def message_calls():
        with telegram._lock:
            return [
                (method, body.get("message_id"), body["text"].rstrip("\n"))
                for _, method, body in telegram._calls
                if method in ("sendMessage", "editMessageText")
            ]

    with Gateway(home, telegram):
        alpha = open_context(home, "alpha", "job_alpha")["token"]
        beta = open_context(home, "beta", "job_beta")["token"]

        def request(event_id, payload, topic="topic_alpha"):
            return {"id": event_id, "kind": "text", "topic": topic, "payload": payload}

        # Submitted together: the edit follows its original.
        rpc_value(home, "delivery.submit", request("news", {"text": "one"}), alpha)
        edit = request("news-2", {"text": "two", "edit_event_id": "news", "edit_only": True})
        rpc_value(home, "delivery.submit", edit, alpha)
        edited = wait_for(lambda: event_status(home, "news-2", "delivered"), timeout=8.0)
        assert edited["receipt"] == event_status(home, "news", "delivered")["receipt"]
        message_id = edited["receipt"][0]["message_id"]
        assert message_calls() == [("sendMessage", None, "one"), ("editMessageText", message_id, "two")]
        assert rpc_value(home, "delivery.submit", edit, alpha)["status"] == "delivered"

        assert_rpc_rejected(rpc(home, "delivery.submit", request("beta-edit", {"text": "x", "edit_event_id": "news"}), beta))
        assert_rpc_rejected(rpc(home, "delivery.submit", request("peer-edit", {"text": "x", "edit_event_id": "news"}, "topic_peer"), alpha))

        # A message position written by a module is dropped, also on a repeat.
        forged = request("forged", {"text": "new", "edit_message_id": message_id})
        for _ in range(2):
            rpc_value(home, "delivery.submit", forged, alpha)
        wait_for(lambda: event_status(home, "forged", "delivered"))
        assert message_calls()[-1] == ("sendMessage", None, "new")
        with sqlite3.connect(home / "gateway/state.sqlite3") as database:
            stored = database.execute("SELECT payload FROM events WHERE id='forged'").fetchone()[0]
        assert json.loads(stored) == {"text": "new"}

        # A placeholder from before v0.5.36 may name only the last part of a longer text.
        retained(home, "old", "text", {"text": "old"}, {"message_id": 17, "chat_id": 101})
        rpc_value(home, "delivery.submit", request("old-2", {"text": "newer", "edit_event_id": "old"}), alpha)
        wait_for(lambda: event_status(home, "old-2", "delivered"))
        assert message_calls()[-1] == ("sendMessage", None, "newer")
