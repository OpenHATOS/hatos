"""Tests for the Firefox limitation records in docs/firefox.md (specs/001-firefox-on-hatos, T100, FR-016, SC-009).

data-model.md (Limitation record) gives four fields per limit: `summary`, `issue`, `doc_anchor` and
`workaround_default`. docs/firefox.md keeps them in the table under "### Limitation records". Each
row must name a GitHub issue in the form the table shows, and each anchor must exist in the same
document. These tests read the document and make no network request; they do not check that the
issue is open or carries the `limitation` label.
"""
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]
DOC = ROOT / "docs" / "firefox.md"
ISSUE_URL = "https://github.com/OpenHATOS/hatos/issues/"
FIELDS = ("summary", "issue", "doc_anchor", "workaround_default")


def records_table(text):
    """Return the rows of the table under '### Limitation records', as lists of cell strings."""
    section = text.split("### Limitation records", 1)
    if len(section) != 2:
        raise AssertionError("docs/firefox.md has no '### Limitation records' section")
    rows = []
    header = None
    for line in section[1].splitlines():
        if line.startswith("## ") or line.startswith("### "):
            break
        if not line.startswith("|"):
            continue
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if header is None:
            header = cells
        elif set(line.replace("|", "").strip()) <= {"-", " ", ":"}:
            continue
        else:
            rows.append(dict(zip(header, cells)))
    if header is None or tuple(header) != FIELDS:
        raise AssertionError(f"the table header must be {' | '.join(FIELDS)}, not {header}")
    return rows


def anchors(text):
    """Anchors the document defines: explicit id attributes and heading slugs."""
    found = set(re.findall(r'id="([^"]+)"', text))
    for heading in re.findall(r"^#+ (.+)$", text, flags=re.MULTILINE):
        slug = re.sub(r"[^\w\- ]", "", heading.strip().lower()).replace(" ", "-")
        found.add(slug)
    return found


class LimitationRecordTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.text = DOC.read_text()
        cls.rows = records_table(cls.text)

    def test_the_known_limits_have_records(self):
        summaries = " ".join(row["summary"].lower() for row in self.rows)

        self.assertIn("sandbox", summaries)
        self.assertIn("software", summaries)
        self.assertGreaterEqual(len(self.rows), 10)

    def test_every_summary_is_one_sentence_and_not_empty(self):
        for row in self.rows:
            self.assertTrue(row["summary"], "empty summary")
            self.assertEqual(row["summary"].count(". "), 0, f"more than one sentence: {row['summary']}")
            self.assertTrue(row["summary"].endswith("."), f"no full stop: {row['summary']}")

    def test_every_record_names_an_issue_in_the_issue_number_format(self):
        pattern = re.compile(r"^\[#(\d+)\]\(" + re.escape(ISSUE_URL) + r"(\d+)\)$")
        for row in self.rows:
            match = pattern.match(row["issue"])
            self.assertIsNotNone(match, f"issue is not [#N](issue URL): {row['issue']}")
            self.assertEqual(match.group(1), match.group(2), f"link text and URL differ: {row['issue']}")
            self.assertGreater(int(match.group(1)), 0)

    def test_each_record_has_its_own_issue(self):
        issues = [row["issue"] for row in self.rows]

        self.assertEqual(len(issues), len(set(issues)), "two records name the same issue")

    def test_every_doc_anchor_exists_in_the_document(self):
        defined = anchors(self.text)
        pattern = re.compile(r"^\[([a-z0-9-]+)\]\(#([a-z0-9-]+)\)$")
        for row in self.rows:
            match = pattern.match(row["doc_anchor"])
            self.assertIsNotNone(match, f"doc_anchor is not [name](#name): {row['doc_anchor']}")
            self.assertEqual(match.group(1), match.group(2))
            self.assertIn(match.group(2), defined, f"no anchor {match.group(2)} in docs/firefox.md")

    def test_every_record_states_a_workaround_or_none(self):
        for row in self.rows:
            self.assertTrue(row["workaround_default"], f"no workaround_default for {row['summary']}")


if __name__ == "__main__":
    unittest.main()
