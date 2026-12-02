"""Small review source with a local, transactional comment sink (Python stdlib)."""
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import sys

DESCRIPTION = dict(id="review-inbox", name="Локальные заявки на ревью",
                   event_kinds=["review_request"], publish_kinds=["review_request"],
                   capabilities=["poll", "inspect", "read_context", "publish_idempotent"])
def database_path(binding_id):
    package = Path(__file__).resolve().parent
    if not binding_id:
        return package / "inbox.sqlite3"
    parent = package
    if re.fullmatch(r"(pkg|legacy)-[0-9a-f]{64}", package.name):
        parent = package.parent / "data" / "review-inbox"
    parent.mkdir(parents=True, exist_ok=True)
    suffix = hashlib.sha256(binding_id.encode("utf-8")).hexdigest()
    return parent / f"inbox-{suffix}.sqlite3"



class Refused(Exception):
    def __init__(self, kind, message):
        super().__init__(message)
        self.kind = kind


def database(binding_id):
    db = sqlite3.connect(database_path(binding_id))
    db.executescript("""
        CREATE TABLE IF NOT EXISTS events (
            seq INTEGER PRIMARY KEY, id TEXT NOT NULL, title TEXT NOT NULL, text TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS comments (
            key TEXT PRIMARY KEY, payload TEXT NOT NULL, body TEXT NOT NULL
        );
        INSERT OR IGNORE INTO events VALUES (
            1, 'sample', 'Проверка инструкции',
            'Инструкция для ревью: откройте настройки и выберите проект. Укажите, какой шаг требует пояснения.'
        );
    """)
    return db


def answer(kind, data):
    return {"type": kind, "data": data}


def dispatch(request, binding_id, parameters):
    method = request["method"]
    if method == "describe":
        return answer("description", DESCRIPTION)
    sub = request["subscription"]
    repository = parameters.get("repository", "demo")
    if sub["repository"] != repository or sub["event_kind"] != "review_request":
        raise Refused("unsupported", "Проверьте имя репозитория и тип review_request.")
    with database(binding_id) as db:
        if method == "read_context":
            if sub.get("branches") and "main" not in sub["branches"]:
                return answer("material", dict(available=False, version="", text=""))
            rows = db.execute("SELECT seq,substr(title,1,160),substr(text,1,512) "
                              "FROM events ORDER BY seq DESC LIMIT 20").fetchall()
            body = "\n".join(f"{seq}. {title} — {text}" for seq, title, text in rows)
            return answer("material", dict(available=True, version=str(rows[0][0]),
                                            text=f"{repository} · main\n{body}"))
        if method == "poll":
            after = int(request.get("cursor") or 0)
            rows = db.execute("SELECT seq,id,title FROM events WHERE seq>? ORDER BY seq LIMIT 21",
                              (after,)).fetchall()
            batch = rows[:20]
            last = str(batch[-1][0]) if batch else str(after)
            visible = not sub.get("branches") or "main" in sub["branches"]
            events = [dict(id=i, version=str(seq), title=t, url="", target_branch="main")
                      for seq, i, t in batch] if visible else []
            return answer("page", dict(events=events, next_cursor=last if len(rows) > 20 else None,
                                       checkpoint=None if len(rows) > 20 else last))
        event = request["event"]
        if method == "publish":
            db.execute("BEGIN IMMEDIATE")
            key = request["key"]
            payload = json.dumps([sub["repository"], sub["event_kind"], event["id"], event["version"],
                                  request["finding"], request["signature"]], sort_keys=True)
            saved = db.execute("SELECT payload FROM comments WHERE key=?", (key,)).fetchone()
            if saved:
                if saved[0] != payload:
                    raise Refused("invalid", "Ключ уже использован для другого замечания.")
                return answer("published", dict(id=key, url=None))
            if request.get("reconcile_only"):
                raise Refused("uncertain", "Подтверждение публикации пока отсутствует.")
        row = db.execute("SELECT seq,text FROM events WHERE id=? ORDER BY seq DESC LIMIT 1",
                         (event["id"],)).fetchone()
        version = str(row[0]) if row else ""
        if method == "inspect":
            return answer("material", dict(available=bool(row), version=version, text=row[1] if row else ""))
        if method != "publish":
            raise Refused("unsupported", "Неизвестный метод.")
        if not row or event["version"] != version:
            raise Refused("stale", "Ревизия заявки изменилась.")
        finding = request["finding"]
        position = finding.get("position")
        location = ""
        if position:
            side = "new" if position.get("new_line") else "old"
            location = f"{position[side + '_path']}:{position[side + '_line']}\n"
        body = location + finding["body"]
        if request["signature"]:
            body = request["signature"] + "\n\n" + body
        db.execute("INSERT INTO comments(key,payload,body) VALUES(?,?,?)", (key, payload, body))
        return answer("published", dict(id=key, url=None))


def main():
    args = sys.argv[1:]
    if args:
        binding = None
        if args[:1] == ["--binding"] and len(args) >= 3:
            binding, args = args[1], args[2:]
        with database(binding) as db:
            if args == ["--comments"]:
                for key, body in db.execute("SELECT key,body FROM comments ORDER BY rowid"):
                    print(key, body, sep="\n")
            elif len(args) == 4 and args[0] == "--add":
                db.execute("INSERT INTO events(id,title,text) VALUES(?,?,?)", args[1:])
            else:
                raise SystemExit("review_inbox.py [--binding ID] --comments | --add ID TITLE TEXT")
        return
    response = {"protocol_version": 1}
    try:
        envelope = json.loads(sys.stdin.buffer.read(256 * 1024 + 1))
        if envelope["protocol_version"] != 1:
            raise Refused("unsupported", "Поддерживается только версия 1.")
        response["result"] = dispatch(envelope["request"], envelope.get("binding_id"),
                                      envelope.get("parameters", {}))
    except Refused as error:
        response["error"] = {"kind": error.kind, "message": str(error)}
    sys.stdout.buffer.write(json.dumps(response, ensure_ascii=False).encode("utf-8"))


if __name__ == "__main__":
    main()
