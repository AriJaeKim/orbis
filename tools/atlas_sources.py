"""Direct crate-entry discovery and render-scoped web asset loading for the Orbis atlas.

No process-global asset cache is kept: each ``WebAssetReader`` lives for a single
render/inventory pass, reads every unique physical script at most once, retains only
compact extracted facts, and releases raw script text immediately.
"""
from __future__ import annotations

from collections.abc import Callable, Iterator
from dataclasses import dataclass
import html
import os
from pathlib import Path
import re
from typing import Final

from tools import atlas_inventory

ENTRY_FILE_RE: Final = re.compile(r"[\w/-]+\.rs")
SCRIPT_SRC_RE: Final = re.compile(r'<script\b[^>]*src="/?(assets/(?:[\w-]+/)*[\w.-]+\.js)"')
LAZY_SCRIPT_RE: Final = re.compile(r'<link\b[^>]*rel="lazy-script" href="/(assets/(?:[\w-]+/)*[\w.-]+\.js)"')
DYNAMIC_IMPORT_RE: Final = re.compile(r'import\(\s*["\']/(assets/(?:[\w-]+/)*[\w.-]+\.js)["\']\s*\)')
PART_DIRECTIVE_RE: Final = re.compile(r"(?m)^//#part ([\w./-]+)$")
HTML_PART_RE: Final = re.compile(r"(?m)^<!--#part (partials/[\w.-]+\.html)-->\r?\n")
EXPORT_RE: Final = re.compile(r"window\.(__fw\w+)\s*=(?!=)")
SETTING_HEADING_RE: Final = re.compile(r"[\w &+()/,-]{1,80}")
SETTING_HTML_RE: Final = re.compile(r'class="setting-group-label"[^>]*>([^<]+)<')
SETTING_EL_RE: Final = re.compile(
    r'el\("div", (?:\{ class: )?"setting-group-label", (?:style: "[^"]*" \}, \[)?"([^"]+)"'
)
SETTING_MAKE_RE: Final = re.compile(r'(?:el|make)\("(?:div|summary)", "([^"]+)", "setting-group-label"\)')
SCRIPT_ID_RE: Final = re.compile(r'<script\b[^>]*\bid="([\w-]+)"')
SUMMARY_RE: Final = re.compile(r"<summary>(?:<span>)?([^<]+)<")
COMPANION_NAME_RE: Final = re.compile(r'class="setting-name"[^>]*>([^<]+)<')

DIRECT_ENTRY_FILES: Final = ("lib.rs", "main.rs")
BUNDLE_PREFIX: Final = "assets/bundles/"
TextReader = Callable[[Path], str]


def _default_read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def expand_html_parts(web_root: Path, page: str, reader: TextReader | None = None) -> str:
    """Replace each ``<!--#part partials/*.html-->`` line with its file, as the daemon serves it."""
    read = _default_read if reader is None else reader
    return HTML_PART_RE.sub(lambda match: read(Path(web_root) / match[1]), page)


def read_stitched_index(root: Path) -> str:
    """The whole dashboard page of the repository at ``root``."""
    web_root = Path(root) / "web"
    return expand_html_parts(web_root, _default_read(web_root / "index.html"))


def _codes(items: list[str] | tuple[str, ...]) -> str:
    return ", ".join(f"`{item}`" for item in items)


@dataclass(frozen=True)
class AssetFacts:
    """Compact facts extracted from a single web script or bundle without raw source text."""

    exports: tuple[str, ...]
    dynamic_imports: tuple[str, ...]
    setting_labels: tuple[str, ...]


def crate_entry_points(crate: Path) -> list[str]:
    """Return ``lib.rs``, ``main.rs``, and ``src/bin/**/*.rs`` without scanning non-bin ``src/``."""
    src = Path(crate) / "src"
    if not src.is_dir():
        return []
    found_files: set[str] = set()
    has_bin_dir = False
    with os.scandir(src) as scan:
        for entry in scan:
            if entry.name in DIRECT_ENTRY_FILES and entry.is_file():
                found_files.add(entry.name)
            elif entry.name == "bin" and entry.is_dir():
                has_bin_dir = True
    entries = [name for name in DIRECT_ENTRY_FILES if name in found_files]
    if has_bin_dir:
        bin_dir = src / "bin"
        bin_entries: list[str] = []
        for dirpath, _dirnames, filenames in os.walk(bin_dir):
            base = Path(dirpath)
            for filename in filenames:
                if not filename.endswith(".rs"):
                    continue
                rel = (base / filename).relative_to(src).as_posix()
                if ENTRY_FILE_RE.fullmatch(rel):
                    bin_entries.append(rel)
        entries.extend(sorted(bin_entries))
    return entries


def web_assets(page: str) -> list[str]:
    """Return classic/module ``<script src="/assets/...">`` paths in document order."""
    return SCRIPT_SRC_RE.findall(page)


def lazy_assets(page: str) -> list[str]:
    """Return ``rel="lazy-script"`` paths that ``fwLoadScript`` loads on demand."""
    return LAZY_SCRIPT_RE.findall(page)


def setting_label(line: str) -> str | None:
    """Extract a validated setting-group label from a markup or JS builder line."""
    match = SETTING_HTML_RE.search(line)
    if not match:
        match = SETTING_EL_RE.search(line)
    if not match:
        match = SETTING_MAKE_RE.search(line)
    if match:
        value = html.unescape(match[1]).strip()
        if SETTING_HEADING_RE.fullmatch(value):
            return value
    return None


def _clean_heading(raw: str) -> str | None:
    value = html.unescape(raw).strip()
    return value if SETTING_HEADING_RE.fullmatch(value) else None


def _fold_has_label(lines: list[str], start: int) -> bool:
    """A leading label in the fold body takes precedence over the summary."""
    in_comment = False
    for index in range(start, len(lines)):
        row = lines[index].strip()
        while in_comment or row.startswith("<!--"):
            _, end, row = row.partition("-->")
            in_comment = not end
            if in_comment:
                break
            row = row.lstrip()
        if row and row != '<div class="settings-fold-body">':
            return setting_label(row) is not None
    return False


def _extract_facts(source: str) -> AssetFacts:
    exports = tuple(sorted(set(EXPORT_RE.findall(source))))
    imports: list[str] = []
    for target in DYNAMIC_IMPORT_RE.findall(source):
        if "/generated/" not in target and target not in imports:
            imports.append(target)
    labels: list[str] = []
    if "setting-group-label" in source:
        for line in source.splitlines():
            label = setting_label(line)
            if label and label not in labels:
                labels.append(label)
    return AssetFacts(
        exports=exports,
        dynamic_imports=tuple(imports),
        setting_labels=tuple(labels),
    )


def _merge_facts(parts: list[AssetFacts]) -> AssetFacts:
    exports: set[str] = set()
    imports: list[str] = []
    labels: list[str] = []
    for item in parts:
        exports.update(item.exports)
        for target in item.dynamic_imports:
            if target not in imports:
                imports.append(target)
        for label in item.setting_labels:
            if label not in labels:
                labels.append(label)
    return AssetFacts(
        exports=tuple(sorted(exports)),
        dynamic_imports=tuple(imports),
        setting_labels=tuple(labels),
    )


def extract_asset_settings(
    content: str,
    label_fn: Callable[[str], str | None] = setting_label,
) -> Iterator[tuple[str, tuple[str, str]]]:
    """Yield ``(label, (previous_line, section_text))`` evidence slices from a script."""
    if "setting-group-label" not in content:
        return
    lines = content.splitlines()
    starts = [(i, label) for i, row in enumerate(lines) if (label := label_fn(row))]
    for index, (i, label) in enumerate(starts):
        end = starts[index + 1][0] if index + 1 < len(starts) else len(lines)
        yield label, (lines[i - 1] if i else "", "\n".join(lines[i:end]))


def read_web_asset(root: Path, rel_path: str, reader: TextReader | None = None) -> str:
    """Read a dashboard script fresh from disk, joining bundle ``//#part`` entries in order."""
    read = _default_read if reader is None else reader
    web_root = Path(root) / "web"
    source = read(web_root / rel_path)
    if not rel_path.startswith(BUNDLE_PREFIX):
        return source
    parts = PART_DIRECTIVE_RE.findall(source)
    if not parts:
        return source
    bundles_root = web_root / "assets/bundles"
    return "".join(read(bundles_root / part) for part in parts)


def dynamic_assets(root: Path, page: str, reader: TextReader | None = None) -> list[str]:
    """Return dynamic ES module imports using a single-pass, non-cached reader."""
    return WebAssetReader(root, reader=reader).dynamic_assets(page)


def asset_settings(
    root: Path,
    line: str,
    reader: TextReader | None = None,
) -> Iterator[tuple[str, tuple[str, str]]]:
    """Yield generated setting-group evidence slices for scripts referenced on ``line``."""
    for path in web_assets(line):
        yield from extract_asset_settings(read_web_asset(root, path, reader=reader))


class WebAssetReader:
    """Render-scoped web asset reader that reads each physical file at most once.

    Raw source text is dropped immediately after extracting ``AssetFacts``. No
    module-level or cross-render state is retained.
    """

    def __init__(self, root: Path, reader: TextReader | None = None) -> None:
        self.root = Path(root)
        self.web_root = self.root / "web"
        self.bundles_root = self.web_root / "assets/bundles"
        self._reader: TextReader = _default_read if reader is None else reader
        self._file_facts: dict[Path, AssetFacts] = {}
        self._bundle_facts: dict[Path, AssetFacts] = {}

    def _read_file_facts(self, path: Path) -> AssetFacts:
        key = path.resolve()
        cached = self._file_facts.get(key)
        if cached is not None:
            return cached
        source = self._reader(key)
        facts = _extract_facts(source)
        del source
        self._file_facts[key] = facts
        return facts

    def facts(self, rel_path: str) -> AssetFacts:
        """Return compact extracted facts for a web asset, reading each physical file once."""
        asset_path = (self.web_root / rel_path).resolve()
        if not rel_path.startswith(BUNDLE_PREFIX):
            return self._read_file_facts(asset_path)
        cached = self._bundle_facts.get(asset_path)
        if cached is not None:
            return cached
        file_cached = self._file_facts.get(asset_path)
        if file_cached is not None:
            return file_cached
        source = self._reader(asset_path)
        parts = PART_DIRECTIVE_RE.findall(source)
        if not parts:
            facts = _extract_facts(source)
            del source
            self._file_facts[asset_path] = facts
            return facts
        del source
        part_facts = [self._read_file_facts(self.bundles_root / part) for part in parts]
        merged = _merge_facts(part_facts)
        self._bundle_facts[asset_path] = merged
        return merged

    def dynamic_assets(self, page: str) -> list[str]:
        """Return ES modules loaded via dynamic ``import('/assets/...')`` in discovery order."""
        found: list[str] = []
        for path in web_assets(page) + lazy_assets(page):
            for target in self.facts(path).dynamic_imports:
                if target not in found:
                    found.append(target)
        return found

    def web_inventory(
        self,
        page: str | None = None,
    ) -> tuple[dict[str, int], dict[str, int], list[list[str]], list[str]]:
        """Collect ``(tabs, settings, scripts, contracts)`` reading each physical file once."""
        if page is None:
            shell = self._reader(self.web_root / "index.html")
            page = expand_html_parts(self.web_root, shell, self._reader)
        lines = page.splitlines()
        scripts: list[list[str]] = []
        settings: dict[str, int] = {}
        tabs = atlas_inventory.primary_tabs(lines)
        current: tuple[str, int] | None = None
        pending_fold = False
        pending_companion = False
        for number, line in enumerate(lines, 1):
            start = SCRIPT_ID_RE.search(line)
            if start:
                current = (start[1], number)
            if current and "</script>" in line:
                name, first = current
                block = "\n".join(lines[first - 1:number])
                if assets := web_assets(block):
                    exports = self.facts(assets[0]).exports
                else:
                    exports = tuple(sorted(set(EXPORT_RE.findall(block))))
                scripts.append([name, _codes(exports) or "—"])
                current = None
            if 'class="setting-group is-fold-card"' in line:
                pending_fold = True
            elif 'id="settingsCompanionGroup"' in line:
                pending_companion = True
            if label := setting_label(line):
                settings.setdefault(label, number)
                pending_fold = False
                pending_companion = False
            elif pending_fold and "<summary>" in line:
                if not _fold_has_label(lines, number):
                    if match := SUMMARY_RE.search(line):
                        if label := _clean_heading(match[1]):
                            settings.setdefault(label, number)
                pending_fold = False
            elif pending_companion and 'class="setting-name"' in line:
                if match := COMPANION_NAME_RE.search(line):
                    if label := _clean_heading(match[1]):
                        settings.setdefault(label, number)
                pending_companion = False
            if "<script" in line and "src=" in line:
                for path in web_assets(line):
                    for label in self.facts(path).setting_labels:
                        settings.setdefault(label, number)
        contract_names = set(EXPORT_RE.findall(page))
        all_assets = web_assets(page) + lazy_assets(page) + self.dynamic_assets(page)
        for path in all_assets:
            contract_names.update(self.facts(path).exports)
        return tabs, settings, scripts, sorted(contract_names)
