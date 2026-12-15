#!/usr/bin/env python3
"""Memento card storage, spaced-repetition engine, and CSV I/O.

Stdlib-only. All output is JSON for agent parsing.
Data file: $HERMES_HOME/skills/productivity/memento-flashcards/data/cards.json
"""

import argparse
import csv
import json
import os
import sys
import tempfile
import uuid
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import NoReturn

_HERMES_HOME = Path(os.environ.get("HERMES_HOME", Path.home() / ".hermes"))
DATA_DIR = _HERMES_HOME / "skills" / "productivity" / "memento-flashcards" / "data"
CARDS_FILE = DATA_DIR / "cards.json"

RETIRED_SENTINEL = "9999-12-31T23:59:59+00:00"


def _now() -> datetime:
    return datetime.now(timezone.utc)


def _iso(dt: datetime) -> str:
    return dt.isoformat()


def _fail(message: str) -> NoReturn:
    _out({"ok": False, "error": message})
    raise SystemExit(1)


def _load() -> dict:
    try:
        with CARDS_FILE.open(encoding="utf-8") as f:
            data = json.load(f)
    except FileNotFoundError:
        return {"cards": [], "version": 1}
    except ValueError:
        _fail("Cannot decode cards.json. Check the file before retrying.")

    cards = data.get("cards") if isinstance(data, dict) else None
    if not isinstance(cards, list) or data.get("version", 1) != 1:
        _fail("Invalid or unsupported cards.json. Check the file before retrying.")
    fields = ("id", "question", "answer", "collection", "status", "next_review_at")
    for card in cards:
        if not isinstance(card, dict) or not all(isinstance(card.get(key), str) for key in fields):
            _fail("Invalid card in cards.json.")
        if not isinstance(card.get("ease_streak", 0), int):
            _fail("Invalid review streak in cards.json.")
    return data


@contextmanager
def _atomic_writer(path: Path):
    if path.is_symlink() or (path.exists() and not path.is_file()):
        _fail("Choose a regular file as the destination.")
    fd, tmp = tempfile.mkstemp(dir=path.parent, suffix=".tmp")
    try:
        with os.fdopen(fd, "w", newline="", encoding="utf-8") as f:
            yield f
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def _save(data: dict) -> None:
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    with _atomic_writer(CARDS_FILE) as f:
        json.dump(data, f, indent=2, ensure_ascii=False)
        f.write("\n")


def _out(obj: object) -> None:
    json.dump(obj, sys.stdout, indent=2, ensure_ascii=False)
    sys.stdout.write("\n")


def _new_card(question: str, answer: str, collection: str, now: str, video_id=None) -> dict:
    if not all(isinstance(value, str) and value.strip() for value in (question, answer)):
        _fail("Each card needs a non-empty question and answer.")
    return {
        "id": str(uuid.uuid4()),
        "question": question,
        "answer": answer,
        "collection": collection,
        "status": "learning",
        "ease_streak": 0,
        "next_review_at": now,
        "created_at": now,
        "video_id": video_id,
        "last_user_answer": None,
    }


def cmd_add(args: argparse.Namespace) -> None:
    data = _load()
    card = _new_card(args.question, args.answer, args.collection or "General", _iso(_now()))
    data["cards"].append(card)
    _save(data)
    _out({"ok": True, "card": card})


def cmd_add_quiz(args: argparse.Namespace) -> None:
    data = _load()
    try:
        questions = json.loads(args.questions)
    except json.JSONDecodeError as exc:
        _fail(f"Invalid JSON for --questions: {exc}")
    if not isinstance(questions, list) or not all(isinstance(qa, dict) for qa in questions):
        _fail("Expected a JSON array of question and answer objects.")

    existing = [c for c in data["cards"] if c.get("video_id") == args.video_id]
    if existing:
        _out({"ok": True, "skipped": True, "reason": "duplicate_video_id", "existing_count": len(existing), "cards": existing})
        return

    now = _iso(_now())
    created = [
        _new_card(qa.get("question"), qa.get("answer"), args.collection or "Quiz", now, args.video_id)
        for qa in questions
    ]
    if created:
        data["cards"].extend(created)
        _save(data)
    _out({"ok": True, "created_count": len(created), "cards": created})


def _is_due(card: dict, now: datetime) -> bool:
    if card["status"] == "retired":
        return False
    try:
        return datetime.fromisoformat(card["next_review_at"]) <= now
    except (TypeError, ValueError):
        _fail("Invalid review time in cards.json.")


def cmd_due(args: argparse.Namespace) -> None:
    data = _load()
    now = _now()
    due = [
        card for card in data["cards"]
        if (not args.collection or card["collection"] == args.collection)
        and _is_due(card, now)
    ]
    _out({"ok": True, "count": len(due), "cards": due})


def cmd_rate(args: argparse.Namespace) -> None:
    data = _load()
    now = _now()
    card = next((c for c in data["cards"] if c["id"] == args.id), None)
    if card is None:
        _fail(f"Card not found: {args.id}")

    rating = args.rating
    user_answer = getattr(args, "user_answer", None)
    if user_answer is not None:
        card["last_user_answer"] = user_answer

    if rating == "retire":
        card["status"] = "retired"
        card["next_review_at"] = RETIRED_SENTINEL
        card["ease_streak"] = 0
    else:
        days = {"hard": 1, "good": 3, "easy": 7}[rating]
        card["next_review_at"] = _iso(now + timedelta(days=days))
        card["ease_streak"] = card.get("ease_streak", 0) + 1 if rating == "easy" else 0
        if card["ease_streak"] >= 3:
            card["status"] = "retired"

    _save(data)
    _out({"ok": True, "card": card})


def cmd_list(args: argparse.Namespace) -> None:
    data = _load()
    cards = data["cards"]
    if args.collection:
        cards = [c for c in cards if c["collection"] == args.collection]
    if args.status:
        cards = [c for c in cards if c["status"] == args.status]
    _out({"ok": True, "count": len(cards), "cards": cards})


def cmd_stats(args: argparse.Namespace) -> None:
    data = _load()
    now = _now()
    total = len(data["cards"])
    learning = retired = due_now = 0
    collections: dict[str, int] = {}
    for c in data["cards"]:
        retired += c["status"] == "retired"
        learning += c["status"] == "learning"
        due_now += _is_due(c, now)
        name = c["collection"]
        collections[name] = collections.get(name, 0) + 1

    _out({
        "ok": True,
        "total": total,
        "learning": learning,
        "retired": retired,
        "due_now": due_now,
        "collections": collections,
    })


def cmd_export(args: argparse.Namespace) -> None:
    data = _load()
    output_path = Path(args.output).expanduser()
    if output_path.resolve() == CARDS_FILE.resolve() or (
        output_path.exists() and CARDS_FILE.exists() and output_path.samefile(CARDS_FILE)
    ):
        _fail("Choose an export file other than cards.json.")
    with _atomic_writer(output_path) as f:
        writer = csv.writer(f)
        for card in data["cards"]:
            writer.writerow([card["question"], card["answer"], card["collection"]])
    _out({"ok": True, "exported": len(data["cards"]), "path": str(output_path)})


def cmd_import(args: argparse.Namespace) -> None:
    data = _load()
    now = _iso(_now())
    file_path = Path(args.file).expanduser()
    if not file_path.exists():
        _fail(f"File not found: {file_path}")

    created = skipped = 0
    with file_path.open(newline="", encoding="utf-8") as f:
        for row in csv.reader(f):
            if len(row) < 2 or not row[0].strip() or not row[1].strip():
                skipped += 1
                continue
            collection = row[2].strip() if len(row) >= 3 else ""
            data["cards"].append(_new_card(
                row[0].strip(), row[1].strip(), collection or args.collection or "Imported", now
            ))
            created += 1

    if created:
        _save(data)
    _out({"ok": True, "imported": created, "skipped": skipped})


def cmd_delete(args: argparse.Namespace) -> None:
    data = _load()
    original = len(data["cards"])
    data["cards"] = [c for c in data["cards"] if c["id"] != args.id]
    removed = original - len(data["cards"])
    if removed == 0:
        _fail(f"Card not found: {args.id}")
    _save(data)
    _out({"ok": True, "deleted": args.id})


def cmd_delete_collection(args: argparse.Namespace) -> None:
    data = _load()
    original = len(data["cards"])
    data["cards"] = [c for c in data["cards"] if c["collection"] != args.collection]
    removed = original - len(data["cards"])
    _save(data)
    _out({"ok": True, "deleted_count": removed, "collection": args.collection})


# ── CLI ──────────────────────────────────────────────────────────────────────

def main() -> None:
    parser = argparse.ArgumentParser(description="Memento flashcard manager")
    sub = parser.add_subparsers(dest="command", required=True)

    p_add = sub.add_parser("add", help="Create one card")
    p_add.add_argument("--question", required=True)
    p_add.add_argument("--answer", required=True)
    p_add.add_argument("--collection", default="General")

    p_quiz = sub.add_parser("add-quiz", help="Batch-add quiz cards")
    p_quiz.add_argument("--video-id", required=True)
    p_quiz.add_argument("--questions", required=True, help="JSON array of {question, answer}")
    p_quiz.add_argument("--collection", default="Quiz")

    p_due = sub.add_parser("due", help="List due cards")
    p_due.add_argument("--collection", default=None)

    p_rate = sub.add_parser("rate", help="Rate a card")
    p_rate.add_argument("--id", required=True)
    p_rate.add_argument("--rating", required=True, choices=["easy", "good", "hard", "retire"])
    p_rate.add_argument("--user-answer", default=None)

    p_list = sub.add_parser("list", help="List cards")
    p_list.add_argument("--collection", default=None)
    p_list.add_argument("--status", default=None, choices=["learning", "retired"])

    sub.add_parser("stats", help="Show statistics")

    p_export = sub.add_parser("export", help="Export cards to CSV")
    p_export.add_argument("--output", required=True)

    p_import = sub.add_parser("import", help="Import cards from CSV")
    p_import.add_argument("--file", required=True)
    p_import.add_argument("--collection", default="Imported")

    p_del = sub.add_parser("delete", help="Delete one card")
    p_del.add_argument("--id", required=True)

    p_delcol = sub.add_parser("delete-collection", help="Delete all cards in a collection")
    p_delcol.add_argument("--collection", required=True)

    args = parser.parse_args()
    cmd_map = {
        "add": cmd_add,
        "add-quiz": cmd_add_quiz,
        "due": cmd_due,
        "rate": cmd_rate,
        "list": cmd_list,
        "stats": cmd_stats,
        "export": cmd_export,
        "import": cmd_import,
        "delete": cmd_delete,
        "delete-collection": cmd_delete_collection,
    }
    try:
        cmd_map[args.command](args)
    except (OSError, csv.Error, UnicodeError) as exc:
        _fail(f"Cannot process the card file: {exc}")


if __name__ == "__main__":
    main()
