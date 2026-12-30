# Torto interface translations

The desktop, Android and iOS clients share these UTF-8 catalogs. The simplified
Chinese and English strings live in their two-argument call sites. The English
string serves as the lookup key and fallback for other languages. Use a distinct
key for each meaning, for example “Finished” for a shelf filter and “Date finished”
for the date on a book's statistics page.

- Keep all seven JSON files in sync. Preserve the order of positional {n}, %d
  and %s parameters, and preserve line breaks. Pass values separately to the
  mobile localization helpers.
- Register indirect keys such as chart labels in scripts/check-locales.py.
  Run python3 scripts/check-locales.py from the repository root.
- The book and day counters use AppLanguage::reading_unit in the shared core.
  Exercise Russian counts 1, 2, 5, 11, 21 and 22 when changing the counter UI.
- AppLanguage resolves the interface. The source publication and the translation
  target have their own language settings. Keep identifiers and model protocol
  values independent of localized labels.

The initial catalogs were machine-assisted and partially reviewed. Check new
labels on a narrow screen, especially German, Russian and French actions.
