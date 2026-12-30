"""Validate shared display resources against literal UI calls on all clients."""
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
LOCALES = ROOT / 'crates/app-core/locales'
MESSAGES = re.compile(
    r'(?:\.text|\btr|\bmobileText|\blocalized)\(\s*"((?:[^"\\]|\\.)*)"\s*,\s*"((?:[^"\\]|\\.)*)"\s*[,)]'
)


def check_source():
    # Statistics builds the period controls and chart labels from tuples.
    used = {"Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"}
    used.update(f"{direction} {unit}" for direction in ("Previous", "Next")
                for unit in ("week", "month", "year"))
    for folder in ('apps/desktop/src', 'apps/android/app/src/main/java', 'apps/ios/Sources', 'crates/app-core/src'):
        for path in (ROOT / folder).rglob('*'):
            if path.suffix not in ('.kt', '.swift', '.rs') or 'test' in path.stem or 'tests' in path.parts:
                continue
            for chinese, english in MESSAGES.findall(path.read_text(encoding='utf-8')):
                if not re.search('[一-龥]', chinese) or not english.strip():
                    continue
                if '\\(' in english or '$' in english:
                    raise ValueError(f'Use a template in {path.name}: {english}')
                used.add(json.loads('"' + english + '"'))
    return used


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError('Duplicate message key')
    return result


def main():
    used = check_source()
    reference = None
    for locale in ['es', 'pt', 'fr', 'ja', 'ru', 'de', 'zh-Hant']:
        catalog = json.loads((LOCALES / (locale + '.json')).read_text(encoding='utf-8'), object_pairs_hook=unique)
        if reference is None:
            reference = set(catalog)
        elif reference != catalog.keys():
            raise ValueError(f'Inconsistent {locale} keys: {sorted(reference ^ catalog.keys())}')
        missing = sorted(used - catalog.keys())
        if missing:
            raise ValueError(f'Missing {locale} messages: {missing}')
        for key, label in catalog.items():
            if not label.strip() or key.count('\n') != label.count('\n') or re.findall(r'\{n\}|%[ds]', key) != re.findall(r'\{n\}|%[ds]', label):
                raise ValueError(f'Invalid {locale} message for {key!r}')
    print(f'Checked {len(used)} required UI messages and {len(reference)} entries per catalog in seven catalogs.')


if __name__ == '__main__':
    main()
