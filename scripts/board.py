#!/usr/bin/env python3
"""docs/BOARD.md as a board in the browser, on this machine only.

    scripts/board.py            # http://127.0.0.1:8765
    scripts/board.py 9000       # another port

The file is read on every request and the page asks again every two
seconds, so a card moved in the editor moves on the page. Nothing is
written: the board is still edited by moving its lines.
"""

import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

BOARD = Path(__file__).resolve().parent.parent / "docs" / "BOARD.md"

PAGE = r"""<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Scout board</title>
<style>
:root {
  --bg: #f4f1ea; --col: #ebe7dd; --card: #fffdf8; --ink: #2b2a27; --dim: #77736a;
  --line: #d9d3c5; --accent: #2f6f8f; --done: #5c8a4a; --code: #efe9db;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #17191c; --col: #1f2226; --card: #282c31; --ink: #e4e1d9; --dim: #9a968c;
    --line: #363b42; --accent: #7db8d6; --done: #8fbf7a; --code: #1b1e22;
  }
}
* { box-sizing: border-box; }
html, body { height: 100%; margin: 0; }
body {
  background: var(--bg); color: var(--ink);
  font: 14px/1.45 -apple-system, "Segoe UI", system-ui, sans-serif;
  display: flex; flex-direction: column;
}
header { display: flex; gap: 16px; align-items: center; padding: 12px 16px; flex-wrap: wrap; }
h1 { font-size: 17px; margin: 0; }
#count { color: var(--dim); }
#q {
  margin-left: auto; width: min(320px, 100%); padding: 6px 10px; font: inherit;
  color: var(--ink); background: var(--card); border: 1px solid var(--line); border-radius: 6px;
}
#err { color: #c0392b; }
main { flex: 1; min-height: 0; display: flex; gap: 12px; padding: 0 16px 16px; overflow-x: auto; }
section {
  flex: 0 0 320px; display: flex; flex-direction: column; min-height: 0;
  background: var(--col); border-radius: 10px;
}
section > h2 { font-size: 13px; margin: 0; padding: 10px 12px 2px; display: flex; gap: 8px; align-items: baseline; }
section > h2 small { color: var(--dim); font-weight: 400; }
section > h2 .n { margin-left: auto; color: var(--dim); font-weight: 400; }
.kind { font-size: 11px; text-transform: uppercase; letter-spacing: .06em; color: var(--accent); padding: 0 12px; }
.done .kind { color: var(--done); }
.cards { overflow-y: auto; padding: 8px; display: flex; flex-direction: column; gap: 8px; }
.note { color: var(--dim); font-size: 12px; padding: 0 4px 4px; }
.empty { color: var(--dim); font-style: italic; padding: 4px; }
details {
  background: var(--card); border: 1px solid var(--line); border-radius: 8px; padding: 8px 10px;
}
summary { cursor: pointer; list-style: none; font-weight: 600; }
summary::-webkit-details-marker { display: none; }
summary .date { display: block; font-weight: 400; font-size: 12px; color: var(--dim); }
details p { margin: 8px 0 0; color: var(--ink); overflow-wrap: anywhere; }
details:not([open]) summary.has::after { content: " …"; color: var(--dim); font-weight: 400; }
code { font: 12px ui-monospace, Menlo, monospace; background: var(--code); padding: 1px 4px; border-radius: 4px; }
</style>
<header>
  <h1>Scout board</h1><span id="count"></span><span id="err"></span>
  <input id="q" type="search" placeholder="Filter cards" autofocus>
</header>
<main id="board"></main>
<script>
const esc = s => s.replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
const inline = s => esc(s)
  .replace(/`([^`]+)`/g, '<code>$1</code>')
  .replace(/\*\*([^*]+)\*\*/g, '<b>$1</b>')
  .replace(/(^|[\s(])_([^_]+)_(?=[\s.,;:)]|$)/g, '$1<i>$2</i>');

function card(line) {
  const done = line.startsWith('- [x]');
  let rest = line.slice(6), date = '';
  const d = rest.match(/^(\d{4}-\d{2}-\d{2}) — /);
  if (d) { date = d[1]; rest = rest.slice(d[0].length); }
  let title, body;
  const b = rest.match(/^\*\*(.+?)\*\*\s*/);
  if (b) { title = b[1]; body = rest.slice(b[0].length).replace(/^(— |: ?)/, ''); }
  else { const i = rest.indexOf(' — '); title = i < 0 ? rest : rest.slice(0, i); body = i < 0 ? '' : rest.slice(i + 3); }
  return { done, date, title, body, text: line.toLowerCase() };
}

function parse(md) {
  const cols = []; let top = '', col = null;
  for (const line of md.split('\n')) {
    if (line.startsWith('## ')) { top = line.slice(3); col = { kind: top, name: top, notes: [], cards: [] }; cols.push(col); }
    else if (line.startsWith('### ')) { col = { kind: top, name: line.slice(4), notes: [], cards: [] }; cols.push(col); }
    else if (!col) continue;
    else if (/^- \[[ x]\] /.test(line)) col.cards.push(card(line));
    else if (line.trim() && line.trim() !== '_(nothing)_') col.notes.push(line);
  }
  // "## Backlog" itself holds nothing; its groups are the columns.
  return cols.filter(c => c.cards.length || c.notes.length || c.kind === c.name && c.name !== 'Backlog');
}

let cols = [], last = null;
const open = new Set();

function draw() {
  const q = document.getElementById('q').value.trim().toLowerCase();
  const words = q.split(/\s+/).filter(Boolean);
  let shown = 0, total = 0;
  const html = cols.map(c => {
    const cards = c.cards.filter(k => words.every(w => k.text.includes(w)));
    total += c.cards.length; shown += cards.length;
    if (q && !cards.length) return '';
    const body = cards.map(k => {
      const id = c.name + '|' + k.title;
      return `<details data-id="${esc(id)}"${open.has(id) ? ' open' : ''}>` +
        `<summary class="${k.body ? 'has' : ''}">${k.date ? `<span class="date">${k.date}</span>` : ''}${inline(k.title)}</summary>` +
        (k.body ? `<p>${inline(k.body)}</p>` : '') + `</details>`;
    }).join('') || '<div class="empty">nothing</div>';
    return `<section class="${c.kind === 'Done' ? 'done' : ''}">` +
      (c.kind !== c.name ? `<div class="kind" style="padding-top:10px">${esc(c.kind)}</div>` : '') +
      `<h2>${esc(c.name)}<span class="n">${cards.length}</span></h2>` +
      `<div class="cards">${c.notes.map(n => `<div class="note">${inline(n)}</div>`).join('')}${body}</div></section>`;
  }).join('');
  const board = document.getElementById('board');
  const at = [...board.querySelectorAll('.cards')].map(e => e.scrollTop), x = board.scrollLeft;
  board.innerHTML = html;
  if (!q) [...board.querySelectorAll('.cards')].forEach((e, i) => e.scrollTop = at[i] || 0);
  board.scrollLeft = x;
  document.getElementById('count').textContent = q ? `${shown} of ${total} cards` : `${total} cards`;
}

document.getElementById('board').addEventListener('toggle', e => {
  const id = e.target.dataset && e.target.dataset.id;
  if (id) e.target.open ? open.add(id) : open.delete(id);
}, true);
document.getElementById('q').addEventListener('input', draw);

async function load() {
  const err = document.getElementById('err');
  try {
    const r = await fetch('/board.md', { cache: 'no-store' });
    if (!r.ok) throw new Error(r.status);
    const md = await r.text();
    err.textContent = '';
    if (md !== last) { last = md; cols = parse(md); draw(); }
  } catch (e) { err.textContent = 'the server is not answering'; }
}
load(); setInterval(load, 2000);
</script>
</html>
"""


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path == "/":
            self.send(200, "text/html; charset=utf-8", PAGE.encode())
        elif path == "/board.md":
            try:
                self.send(200, "text/markdown; charset=utf-8", BOARD.read_bytes())
            except OSError as e:
                self.send(500, "text/plain; charset=utf-8", str(e).encode())
        else:
            self.send(404, "text/plain; charset=utf-8", b"not found")

    def send(self, status, kind, body):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8765
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    print(f"the board is at http://127.0.0.1:{port}  (Ctrl-C to stop)")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
