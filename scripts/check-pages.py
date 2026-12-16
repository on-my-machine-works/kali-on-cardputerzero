"""Check a GitHub Pages build with python3 scripts/check-pages.py _site."""

from html.parser import HTMLParser
from pathlib import Path
import sys
import xml.etree.ElementTree as ET


class Head(HTMLParser):
    def __init__(self):
        super().__init__()
        self.canonicals = []
        self.meta = {}

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag == "link" and attrs.get("rel") == "canonical":
            self.canonicals.append(attrs.get("href"))
        elif tag == "meta":
            key = attrs.get("property") or attrs.get("name")
            self.meta[key] = attrs.get("content")


def check(output):
    source = Path(__file__).resolve().parents[1]
    cname = (source / "CNAME").read_text()
    assert (output / "CNAME").read_text() == cname, "CNAME mismatch"
    origin = "https://" + cname.strip()
    robots = (output / "robots.txt").read_text().strip()
    assert robots == f"User-agent: *\nAllow: /\n\nSitemap: {origin}/sitemap.xml", robots

    public = {origin + "/"}
    for doc in (source / "docs").glob("*.md"):
        name = "" if doc.name == "README.md" else doc.with_suffix(".html").name
        public.add(origin + "/docs/" + name)

    sitemap = ET.parse(output / "sitemap.xml")
    urls = [loc.text for loc in sitemap.iter("{http://www.sitemaps.org/schemas/sitemap/0.9}loc")]
    assert set(urls) == public, set(urls) ^ public
    assert len(urls) == len(public), "Duplicate sitemap URLs"

    rendered = set()
    for path in output.rglob("*.html"):
        url = origin + "/" + path.relative_to(output).as_posix().removesuffix("index.html")
        head = Head()
        head.feed(path.read_text().partition("</head>")[0])
        assert head.canonicals == [url], path
        assert head.meta.get("og:url") == url, path
        for key in ("og:image", "twitter:image"):
            assert head.meta.get(key, "").startswith(origin + "/"), (path, key)
        noindex = "noindex" in head.meta.get("robots", "")
        assert noindex == (url not in public), path
        rendered.add(url)

    assert public <= rendered, public - rendered
    print(f"Verified {len(rendered)} HTML pages and {len(public)} sitemap URLs.")


if __name__ == "__main__":
    check(Path(sys.argv[1]))
