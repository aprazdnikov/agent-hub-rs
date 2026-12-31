"""Generate the combined license shipped with Hub, including all target dependencies."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess


def notices():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1"]))
    supplemental = json.loads(Path("packaging/upstream-licenses.json").read_text())
    texts = {}
    yield Path("LICENSE").read_text().strip()
    yield "Third-party notices (including build, development and platform dependencies)"
    for package in sorted(metadata["packages"], key=lambda item: (item["name"], item["version"])):
        if package["id"] in metadata["workspace_members"]:
            continue
        root = Path(package["manifest_path"]).parent
        files = []
        for entry in sorted(root.iterdir()):
            if entry.name.lower().startswith(("license", "licence", "copying", "notice", "authors")):
                files.extend(sorted(entry.rglob("*")) if entry.is_dir() else [entry])
        documents = {str(f.relative_to(root)): f.read_text() for f in files if f.is_file()}
        if not any(name.lower().startswith(("license", "licence", "copying")) for name in documents):
            revision = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
            documents[revision] = supplemental[revision]
        if package["name"] == "epaint_default_fonts":
            for font in sorted((root / "fonts").glob("*.txt")):
                documents[font.name] = font.read_text()
        name = package["name"]
        version = package["version"]
        lines = [f"{name} {version} — {package['license']}",
                 f"https://crates.io/crates/{name}/{version}",
                 package["repository"] or "", ", ".join(package["authors"])]
        if root.parent == Path("ports").resolve():
            lines.append(f"Modified by Hub (ports/{name}, see ports/README.md)")
        for filename, document in documents.items():
            text = "\n".join(line.rstrip() for line in document.strip().splitlines())
            if not text:
                raise ValueError(f"Empty notice for {name}: {filename}")
            digest = hashlib.sha256(text.encode()).hexdigest()
            texts[digest] = text
            lines.append(f"{filename} [{digest}]")
        yield "\n".join(lines)
    for digest, text in sorted(texts.items()):
        yield f"[{digest}]\n{text}"


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--check", action="store_true")
output = Path("packaging/LICENSE")
content = ("\n\n".join(notices()) + "\n").encode()
if parser.parse_args().check:
    if output.read_bytes() != content:
        raise SystemExit("Run python3 scripts/package-licenses.py and review changed notices")
else:
    output.write_bytes(content)
