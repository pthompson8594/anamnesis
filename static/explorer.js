// Anamnesis explorer: a file-manager view of a snapshot, optionally compared
// with the live NAS. Plain JS, no build step. File names come from the NAS,
// so every one is put into the page with textContent, never as HTML.
'use strict';

const $ = (id) => document.getElementById(id);

const st = {
  snap: '',
  mode: 'compare',          // 'compare' | 'browse'
  path: '',
  snaps: [],
  list: null,               // current /api/list result
  visible: [],              // entries shown, in display order
  sel: new Set(),           // selected entry names
  anchor: null,             // name where a shift-range starts
  cursor: null,             // keyboard focus (name)
  sort: { key: 'name', dir: 1 },
  only: false,
  filter: '',
  view: localStorage.getItem('anamnesis.view') || 'details',
  cal: { y: 0, m: 0, day: null },  // calendar month shown and the day whose times are listed
  changes: new Map(),       // folder path -> 'same' | 'differs' | 'unreadable' (from the background scan)
  scan: null,               // last scan progress from /api/changes
  changeList: null,         // /api/change-list result: folders with direct differences
  side: localStorage.getItem('anamnesis.side') || 'tree',
  loadSeq: 0,
  pendingSelect: null,      // name to select after the next load (from ?select=)
};

// ---------- helpers ----------

function el(tag, props, ...kids) {
  const e = document.createElement(tag);
  if (props) {
    for (const [k, v] of Object.entries(props)) {
      if (v === undefined || v === null || v === false) continue;
      if (k === 'class') e.className = v;
      else if (k === 'text') e.textContent = v;
      else if (k === 'dataset') Object.assign(e.dataset, v);
      else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
      else e.setAttribute(k, v === true ? '' : v);
    }
  }
  for (const c of kids.flat()) {
    if (c === null || c === undefined || c === false) continue;
    e.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return e;
}

function fmtSize(n) {
  if (n === undefined || n === null) return '';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let v = n, i = 0;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return i === 0 ? `${n} B` : `${v.toFixed(1)} ${u[i]}`;
}

const EXT_ICONS = [
  ['🎬', 'mkv mp4 avi mov m4v webm ts wmv mpg mpeg flv'],
  ['🎵', 'flac mp3 ogg wav m4a opus aac wma'],
  ['🖼️', 'jpg jpeg png gif webp heic bmp svg tif tiff raw cr2 nef'],
  ['📦', 'zip 7z rar tar gz tgz xz zst bz2 iso img'],
  ['📕', 'pdf epub mobi'],
  ['📝', 'txt md srt sub ass nfo log ini conf cfg csv json xml yaml yml toml'],
  ['📊', 'xls xlsx ods'],
  ['📃', 'doc docx odt rtf'],
];
const ICON_BY_EXT = new Map();
for (const [icon, exts] of EXT_ICONS) for (const x of exts.split(' ')) ICON_BY_EXT.set(x, icon);

function icon(e) {
  if (e.kind === 'dir') return '📁';
  if (e.kind === 'link') return '🔗';
  if (e.kind === 'other') return '⚙️';
  const dot = e.name.lastIndexOf('.');
  return (dot > 0 && ICON_BY_EXT.get(e.name.slice(dot + 1).toLowerCase())) || '📄';
}

function typeName(e) {
  if (e.kind === 'dir') return 'Folder';
  if (e.kind === 'link') return 'Symbolic link';
  if (e.kind === 'other') return 'Special file';
  const dot = e.name.lastIndexOf('.');
  return dot > 0 ? `${e.name.slice(dot + 1).toUpperCase()} file` : 'File';
}

const main = (e) => e.snap || e.live;            // side whose details we show first
const canOpenFile = (e) => e.kind === 'file' && !!e.snap;
const isDir = (e) => e.kind === 'dir';

function qs(obj) {
  return new URLSearchParams(obj).toString();
}

function downloadUrl(e, inline) {
  const p = { snap: st.snap, path: e.path };
  if (inline) p.inline = '1';
  return `/download?${qs(p)}`;
}

// Absolute URL from location.origin: if the page was opened as
// http://user:pass@host/..., relative fetch() URLs would carry the credentials
// and the browser refuses them.
const abs = (u) => new URL(u, location.origin).href;

async function api(url, params) {
  const r = await fetch(abs(`${url}?${qs(params)}`), { headers: { Accept: 'application/json' } });
  let body;
  try { body = await r.json(); } catch { body = null; }
  if (!r.ok) throw new Error((body && body.error) || `${r.status} ${r.statusText}`);
  return body;
}

// Cache of folder listings for the current snapshot+mode (tree and main pane share it).
const cache = new Map();
function getList(path) {
  const key = `${st.snap}\n${st.mode}\n${path}`;
  if (!cache.has(key)) {
    const p = api('/api/list', { snap: st.snap, mode: st.mode, path });
    p.catch(() => cache.delete(key));
    cache.set(key, p);
  }
  return cache.get(key);
}

function parentOf(path) {
  const i = path.lastIndexOf('/');
  return i < 0 ? '' : path.slice(0, i);
}

function normPath(p) {
  return p.split('/').filter((c) => c && c !== '.').join('/');
}

// ---------- URL / history ----------

function urlFor() {
  return `/explore?${qs({ mode: st.mode, snap: st.snap, path: st.path })}`;
}

function readUrl() {
  const p = new URLSearchParams(location.search);
  st.mode = p.get('mode') === 'browse' ? 'browse' : 'compare';
  st.snap = p.get('snap') || st.snap;
  st.path = normPath(p.get('path') || '');
  st.pendingSelect = p.get('select');
}

function navigate(path, push = true) {
  path = normPath(path);
  if (path === st.path && push) { load(); return; }
  st.path = path;
  st.sel.clear(); st.anchor = null; st.cursor = null;
  $('filter').value = ''; st.filter = '';
  if (push) history.pushState(null, '', urlFor());
  load();
}

function resetAll(push = true) {
  cache.clear();
  clearChanges();
  st.sel.clear(); st.anchor = null; st.cursor = null;
  if (push) history.pushState(null, '', urlFor());
  syncControls();
  buildTree();
  load();
}

// ---------- loading ----------

async function load() {
  const seq = ++st.loadSeq;
  renderPathbar();
  const files = $('files');
  files.replaceChildren(el('p', { class: 'msg', text: 'Loading…' }));
  $('status-left').textContent = '';
  try {
    const list = await getList(st.path);
    if (seq !== st.loadSeq) return;
    st.list = list;
    // The server found the cached change scan out of date (this folder changed
    // since): drop the markers so they are fetched again from a fresh scan.
    if (list.rescan) { cache.clear(); cache.set(`${st.snap}\n${st.mode}\n${st.path}`, Promise.resolve(list)); clearChanges(); }
    if (st.pendingSelect) {
      st.sel = new Set([st.pendingSelect]);
      st.anchor = st.cursor = st.pendingSelect;
      st.pendingSelect = null;
    }
    renderFiles();
    const cur = $('files').querySelector('.item.cursor');
    if (cur) cur.scrollIntoView({ block: 'center' });
  } catch (err) {
    if (seq !== st.loadSeq) return;
    st.list = null; st.visible = [];
    files.replaceChildren(el('p', { class: 'msg error', text: err.message }));
    $('status-left').textContent = '';
  }
  revealInTree(st.path);
}

// ---------- path bar ----------

function renderPathbar() {
  const bar = $('pathbar');
  const parts = st.path ? st.path.split('/') : [];
  const kids = [el('button', { type: 'button', class: 'crumb', text: '🖴 NAS', onclick: () => navigate('') })];
  let acc = '';
  for (const p of parts) {
    acc = acc ? `${acc}/${p}` : p;
    const target = acc;
    kids.push(el('span', { class: 'sep', text: '›' }));
    kids.push(el('button', { type: 'button', class: 'crumb', text: p, onclick: () => navigate(target) }));
  }
  bar.replaceChildren(...kids);
}

function editPath() {
  const bar = $('pathbar');
  const input = el('input', { type: 'text', class: 'pathedit', value: st.path, spellcheck: 'false' });
  input.value = st.path;
  bar.replaceChildren(input);
  input.focus(); input.select();
  let done = false;
  const finish = (go) => {
    if (done) return; done = true;
    if (go) navigate(input.value); else renderPathbar();
  };
  input.addEventListener('keydown', (ev) => {
    if (ev.key === 'Enter') finish(true);
    else if (ev.key === 'Escape') finish(false);
    ev.stopPropagation();
  });
  input.addEventListener('blur', () => finish(false));
}

// ---------- main pane ----------

const STATUS_ORDER = { deleted: 0, changed: 1, new: 2, same: 3 };

function columns() {
  if (st.mode === 'compare') {
    return [
      { key: 'name', label: 'Name' },
      { key: 'status', label: 'Status' },
      { key: 'size', label: 'Size (snapshot)', cls: 'num' },
      { key: 'mtime', label: 'Modified (snapshot)' },
      { key: 'lsize', label: 'Size (live)', cls: 'num' },
      { key: 'lmtime', label: 'Modified (live)' },
    ];
  }
  return [
    { key: 'name', label: 'Name' },
    { key: 'size', label: 'Size', cls: 'num' },
    { key: 'mtime', label: 'Modified' },
    { key: 'type', label: 'Type' },
  ];
}

function sortValue(e, key) {
  switch (key) {
    case 'status': return STATUS_ORDER[e.status] ?? 9;
    case 'size': return e.snap ? e.snap.size : -1;
    case 'mtime': return e.snap ? (e.snap.mtime ?? 0) : -1;
    case 'lsize': return e.live ? e.live.size : -1;
    case 'lmtime': return e.live ? (e.live.mtime ?? 0) : -1;
    case 'type': return typeName(e).toLowerCase();
    default: return e.name.toLowerCase();
  }
}

function computeVisible() {
  if (!st.list) return [];
  let v = st.list.entries;
  if (st.mode === 'compare' && st.only) {
    v = v.filter((e) => e.status !== 'same' || (bothDirs(e) && belowState(e) !== 'same'));
  }
  if (st.filter) v = v.filter((e) => e.name.toLowerCase().includes(st.filter));
  const { key, dir } = st.sort;
  return [...v].sort((a, b) => {
    if (isDir(a) !== isDir(b)) return isDir(a) ? -1 : 1;    // folders first, like a file manager
    const x = sortValue(a, key), y = sortValue(b, key);
    if (x < y) return -dir;
    if (x > y) return dir;
    return a.name.toLowerCase() < b.name.toLowerCase() ? -1 : 1;
  });
}

function entryNote(e) {
  return e.note || '';
}

// A folder on both sides whose subtree the scan has not cleared yet.
const bothDirs = (e) => isDir(e) && e.snap && e.live;
const belowState = (e) => (bothDirs(e) ? st.changes.get(e.path) : undefined);

function renderFiles() {
  const files = $('files');
  st.visible = computeVisible();
  // Drop selections that are no longer visible.
  const names = new Set(st.visible.map((e) => e.name));
  for (const n of [...st.sel]) if (!names.has(n)) st.sel.delete(n);

  const banners = [];
  if (st.list.live_missing) banners.push(el('p', { class: 'banner warn', text: 'This folder no longer exists on the live NAS: everything here was deleted.' }));
  if (st.list.snap_missing) banners.push(el('p', { class: 'banner', text: 'This folder did not exist when the snapshot was taken.' }));
  if (st.list.skipped) banners.push(el('p', { class: 'banner', text: `${st.list.skipped} entries with unreadable names were skipped.` }));

  let body;
  if (st.visible.length === 0) {
    let msg = 'This folder is empty.';
    if (st.filter) msg = 'Nothing matches the filter.';
    else if (st.only && st.list.entries.length) msg = 'No differences in this folder.';
    body = el('p', { class: 'msg', text: msg });
  } else if (st.view === 'icons') {
    body = el('div', { class: 'grid' }, st.visible.map(renderTile));
  } else {
    body = renderTable();
  }
  files.replaceChildren(...banners, body);
  renderStatus();
  applyChangeMarkers();
  requestChanges();
}

function renderTable() {
  const cols = columns();
  const head = el('tr', null, cols.map((c) => {
    const active = st.sort.key === c.key;
    return el('th', {
      class: [c.cls, active ? 'sorted' : ''].filter(Boolean).join(' '),
      'aria-sort': active ? (st.sort.dir > 0 ? 'ascending' : 'descending') : 'none',
      onclick: () => {
        st.sort = { key: c.key, dir: active ? -st.sort.dir : 1 };
        renderFiles();
      },
    }, c.label, active ? el('span', { class: 'arrow', text: st.sort.dir > 0 ? ' ▲' : ' ▼' }) : null);
  }));
  const rows = st.visible.map((e) => {
    const note = entryNote(e);
    const nameCell = el('td', { class: 'name' },
      el('span', { class: 'icon', text: icon(e) }),
      el('span', { class: 'fname', text: e.name }),
      bothDirs(e) ? el('span', { class: 'below' }) : null,
      note ? el('span', { class: 'fnote', text: note }) : null);
    const cells = [nameCell];
    if (st.mode === 'compare') {
      cells.push(el('td', null, el('span', { class: 'badge', text: e.status })));
      cells.push(el('td', { class: 'num', text: e.snap && !isDir(e) ? fmtSize(e.snap.size) : '' }));
      cells.push(el('td', { class: 't', text: e.snap && !isDir(e) ? e.snap.time : '' }));
      cells.push(el('td', { class: 'num', text: e.live && e.live && e.kind !== 'dir' ? fmtSize(e.live.size) : '' }));
      cells.push(el('td', { class: 't', text: e.live && e.kind !== 'dir' ? e.live.time : '' }));
    } else {
      cells.push(el('td', { class: 'num', text: isDir(e) ? '' : fmtSize(e.snap.size) }));
      cells.push(el('td', { class: 't', text: e.snap.time }));
      cells.push(el('td', { class: 't', text: typeName(e) }));
    }
    return el('tr', {
      class: rowClass(e),
      dataset: { name: e.name, path: e.path },
      title: e.status === 'deleted' ? 'Deleted: in the snapshot, missing on the live NAS' : undefined,
    }, cells);
  });
  return el('table', { class: 'details' }, el('thead', null, head), el('tbody', null, rows));
}

function renderTile(e) {
  return el('div', { class: rowClass(e) + ' tile', dataset: { name: e.name, path: e.path }, title: e.name },
    el('div', { class: 'ticon', text: icon(e) }),
    el('div', { class: 'tname', text: e.name }),
    e.status && e.status !== 'same' ? el('span', { class: 'badge', text: e.status }) : null,
    bothDirs(e) ? el('span', { class: 'below' }) : null);
}

function rowClass(e) {
  const c = ['item'];
  if (e.status) c.push(`st-${e.status}`);
  if (st.sel.has(e.name)) c.push('selected');
  if (st.cursor === e.name) c.push('cursor');
  return c.join(' ');
}

function updateSelectionClasses() {
  for (const node of $('files').querySelectorAll('.item')) {
    const n = node.dataset.name;
    node.classList.toggle('selected', st.sel.has(n));
    node.classList.toggle('cursor', st.cursor === n);
  }
  renderStatus();
}

function renderStatus() {
  if (!st.list) return;
  const all = st.list.entries;
  const parts = [`${st.visible.length} item${st.visible.length === 1 ? '' : 's'}`];
  if (st.visible.length !== all.length) parts[0] += ` shown of ${all.length}`;
  if (st.mode === 'compare') {
    const n = { deleted: 0, changed: 0, new: 0 };
    for (const e of all) if (e.status in n) n[e.status]++;
    parts.push(`${n.deleted} deleted, ${n.changed} changed, ${n.new} new`);
  }
  if (st.sel.size) {
    const sel = selectedEntries();
    const bytes = sel.reduce((s, e) => s + (e.kind === 'file' && main(e) ? main(e).size : 0), 0);
    parts.push(`${sel.length} selected${bytes ? ` (${fmtSize(bytes)})` : ''}`);
  }
  parts.push(`snapshot ${st.list.snap_label}`);
  $('status-left').textContent = parts.join(' · ');
  $('btn-restore').disabled = restorable(selectedEntries()).length === 0;
}

// ---------- restore ----------

// Only things that exist in the snapshot can be restored from it.
const restorable = (entries) => entries.filter((e) => e.snap);

function restoreWarning(e) {
  if (isDir(e)) {
    if (e.status === 'deleted') return null;
    return 'folder: missing files come back; files already there are kept';
  }
  if (e.status === 'changed') return 'differs from the live copy: the snapshot version goes alongside it';
  if (e.status === 'same') return 'identical copy is there now: nothing to do';
  return null;
}

function startRestore(entries) {
  const items = restorable(entries);
  if (!items.length) { flash('Nothing selected that exists in this snapshot.'); return; }
  Anamnesis.confirmRestore({
    kind: 'snapshot',
    snap: st.snap,
    paths: items.map((e) => e.path),
    title: `Restore ${items.length} item${items.length === 1 ? '' : 's'} from ${st.list.snap_label}?`,
    items: items.map((e) => ({
      label: `${icon(e)} ${e.name}`,
      detail: `to /NAS/${e.path}${e.kind === 'file' ? ` · ${fmtSize(e.snap.size)}` : ''}`,
      warn: st.mode === 'compare' ? restoreWarning(e) : null,
    })),
  });
}

function selectedEntries() {
  return st.visible.filter((e) => st.sel.has(e.name));
}

function entryByName(name) {
  return st.visible.find((e) => e.name === name);
}

// ---------- selection & actions ----------

function selectOnly(name) {
  st.sel = new Set(name === null ? [] : [name]);
  st.anchor = name; st.cursor = name;
  updateSelectionClasses();
}

function selectRange(toName) {
  const names = st.visible.map((e) => e.name);
  const a = names.indexOf(st.anchor ?? toName), b = names.indexOf(toName);
  const [lo, hi] = a < b ? [a, b] : [b, a];
  st.sel = new Set(names.slice(lo, hi + 1));
  st.cursor = toName;
  updateSelectionClasses();
}

function openEntry(e) {
  if (!e) return;
  if (isDir(e)) navigate(e.path);
  else if (canOpenFile(e)) window.open(downloadUrl(e, true), '_blank', 'noopener');
  else if (e.kind === 'file') flash('Only files in the snapshot can be opened here (this one exists only on the live NAS).');
}

function download(e) {
  const a = el('a', { href: downloadUrl(e, false), download: '' });
  document.body.append(a); a.click(); a.remove();
}


let flashTimer;
function flash(msg) {
  const s = $('status-left');
  s.textContent = msg;
  s.classList.add('flash');
  clearTimeout(flashTimer);
  flashTimer = setTimeout(() => { s.classList.remove('flash'); renderStatus(); }, 4000);
}

// ---------- context menu ----------

function showMenu(x, y, items) {
  const m = $('ctxmenu');
  m.replaceChildren(...items.map((it) => it === '-'
    ? el('li', { class: 'sep' })
    : el('li', {
      class: it.disabled ? 'disabled' : '',
      title: it.title,
      onclick: it.disabled ? undefined : () => { hideMenu(); it.run(); },
    }, it.label)));
  m.hidden = false;
  const r = m.getBoundingClientRect();
  m.style.left = `${Math.min(x, innerWidth - r.width - 4)}px`;
  m.style.top = `${Math.min(y, innerHeight - r.height - 4)}px`;
}

function hideMenu() { $('ctxmenu').hidden = true; }

function menuFor(entries) {
  const items = [];
  if (entries.length === 1) {
    const e = entries[0];
    if (isDir(e)) items.push({ label: 'Open folder', run: () => openEntry(e) });
    else items.push({ label: 'Open (preview)', disabled: !canOpenFile(e), run: () => openEntry(e) });
    if (e.kind === 'file') items.push({ label: 'Download', disabled: !canOpenFile(e), run: () => download(e) });
    items.push('-');
    if (isDir(e) && e.snap) {
      items.push(st.mode === 'compare'
        ? { label: 'Browse this folder in the snapshot', run: () => { st.mode = 'browse'; st.path = e.path; resetAll(); } }
        : { label: 'Compare this folder with live', run: () => { st.mode = 'compare'; st.path = e.path; resetAll(); } });
    }
    items.push({ label: 'Copy path', run: () => copyText(`/NAS/${e.path}`) });
  } else {
    const files = entries.filter(canOpenFile);
    items.push({ label: `Download ${files.length} file${files.length === 1 ? '' : 's'}`, disabled: !files.length, run: () => files.forEach(download) });
  }
  items.push('-');
  const r = restorable(entries);
  items.push({
    label: r.length > 1 ? `Restore ${r.length} items…` : 'Restore…',
    disabled: !r.length,
    title: r.length ? undefined : 'Only items that exist in the snapshot can be restored',
    run: () => startRestore(entries),
  });
  return items;
}

function menuForBackground() {
  return [
    { label: 'Up one folder', disabled: !st.path, run: () => navigate(parentOf(st.path)) },
    { label: 'Refresh', run: refresh },
    { label: 'Select all', run: selectAll },
  ];
}

async function copyText(t) {
  try { await navigator.clipboard.writeText(t); flash('Path copied.'); }
  catch {
    // Plain-http pages on a LAN host have no clipboard API; fall back to a prompt.
    window.prompt('Copy the path:', t);
  }
}

function refresh() {
  cache.clear();
  clearChanges();
  restartScan = true;
  buildTree();
  load();
}

function selectAll() {
  st.sel = new Set(st.visible.map((e) => e.name));
  updateSelectionClasses();
}

// ---------- folder tree ----------

const tree = new Map(); // path -> { li, ul, twisty, row, loaded, open }

function buildTree() {
  tree.clear();
  const root = treeNode('🖴 NAS', '', null, true);
  $('tree').replaceChildren(el('ul', { class: 'troot' }, root.li));
  expandNode('');
}

function treeNode(name, path, status, isRoot = false) {
  const twisty = el('span', { class: 'twisty', text: '▸' });
  const row = el('div', { class: `trow${status ? ` st-${status}` : ''}`, title: path ? `/NAS/${path}` : '/NAS' },
    twisty,
    isRoot ? null : el('span', { class: 'icon', text: '📁' }),
    el('span', { class: 'tname', text: name }));
  const ul = el('ul', { hidden: true });
  const li = el('li', null, row, ul);
  // status 'same'/'changed' folders exist on both sides; the root always does.
  const node = { li, ul, twisty, row, loaded: false, open: false, both: isRoot || status === 'same' || status === 'changed' };
  if (node.both) row.append(el('span', { class: 'below' }));
  twisty.addEventListener('click', (ev) => {
    ev.stopPropagation();
    node.open ? collapseNode(path) : expandNode(path);
  });
  row.addEventListener('click', () => navigate(path));
  tree.set(path, node);
  return node;
}

async function expandNode(path) {
  const node = tree.get(path);
  if (!node) return;
  node.open = true;
  node.twisty.textContent = '▾';
  node.ul.hidden = false;
  if (node.loaded) return;
  node.loaded = true;
  node.ul.replaceChildren(el('li', { class: 'tmsg', text: '…' }));
  try {
    const list = await getList(path);
    const dirs = list.entries
      .filter(isDir)
      .sort((a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()));
    node.ul.replaceChildren(...dirs.map((d) => treeNode(d.name, d.path, d.status).li));
    if (!dirs.length) { node.twisty.textContent = ''; node.twisty.classList.add('leaf'); }
    applyChangeMarkers();
    requestChanges();
  } catch (err) {
    node.loaded = false;
    node.ul.replaceChildren(el('li', { class: 'tmsg error', text: err.message }));
  }
  markCurrentInTree();
}

function collapseNode(path) {
  const node = tree.get(path);
  if (!node) return;
  node.open = false;
  node.twisty.textContent = node.twisty.classList.contains('leaf') ? '' : '▸';
  node.ul.hidden = true;
}

async function revealInTree(path) {
  const parts = path ? path.split('/') : [];
  let acc = '';
  await expandNode('');
  for (let i = 0; i < parts.length - 1; i++) {
    acc = acc ? `${acc}/${parts[i]}` : parts[i];
    if (!tree.has(acc)) break;
    await expandNode(acc);
  }
  markCurrentInTree();
}

function markCurrentInTree() {
  markCurrentChange();
  for (const [p, n] of tree) n.row.classList.toggle('current', p === st.path);
  const cur = tree.get(st.path);
  if (cur) cur.row.scrollIntoView({ block: 'nearest' });
}

// ---------- "changes below" markers (background scan) ----------

let changesTimer = null;
let changesInFlight = false;
let restartScan = false;
let changesGen = 0;

function clearChanges() {
  st.changes.clear();
  st.scan = null;
  st.changeList = null;
  clearTimeout(changeListTimer); changeListTimer = null;
  renderChangeList();
  changesGen++;
  clearTimeout(changesTimer); changesTimer = null;
  renderScanStatus();
}

// Folders on screen (list + tree) whose state we don't know yet.
function wantedPaths() {
  const want = new Set();
  if (st.list && st.list.entries) {
    for (const e of st.list.entries) if (bothDirs(e)) want.add(e.path);
    if (!st.list.live_missing && !st.list.snap_missing) want.add(st.list.path);
  }
  for (const [p, n] of tree) if (n.both) want.add(p);
  return [...want].filter((p) => !st.changes.has(p));
}

let resumeArmed = false;
function resumeWhenVisible() {
  if (resumeArmed) return;
  resumeArmed = true;
  document.addEventListener('visibilitychange', function onVis() {
    if (document.hidden) return;
    document.removeEventListener('visibilitychange', onVis);
    resumeArmed = false;
    requestChanges();
    if (!changeListTimer && st.mode === 'compare') changeListTimer = setTimeout(loadChangeList, 300);
  });
}

function requestChanges(delay = 50) {
  if (st.mode !== 'compare' || !st.snap) { renderScanStatus(); return; }
  if (changesTimer || changesInFlight) return;
  changesTimer = setTimeout(pollChanges, delay);
}

async function pollChanges() {
  changesTimer = null;
  // A hidden tab doesn't keep the server's scan alive; resume when shown.
  if (document.hidden) { resumeWhenVisible(); return; }
  const paths = wantedPaths();
  if (!paths.length && !restartScan && st.scan) { renderScanStatus(); return; }
  const gen = changesGen;
  changesInFlight = true;
  try {
    const r = await fetch(abs('/api/changes'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({ snap: st.snap, paths, restart: restartScan }),
    });
    const body = await r.json();
    if (gen !== changesGen) return;              // snapshot/mode changed meanwhile
    if (!r.ok) throw new Error(body.error || r.statusText);
    restartScan = false;
    st.scan = body;
    let changed = false;
    for (const [p, s] of Object.entries(body.states)) {
      if (st.changes.get(p) !== s) { st.changes.set(p, s); changed = true; }
    }
    if (changed) {
      // "Only differences" hides folders once they're known to be clean.
      if (st.only && st.list) renderFiles(); else applyChangeMarkers();
    }
    renderScanStatus();
    if (!body.done && wantedPaths().length) changesTimer = setTimeout(pollChanges, 1500);
    if (!changeListTimer && !(st.changeList && st.changeList.done)) changeListTimer = setTimeout(loadChangeList, 300);
  } catch (err) {
    if (gen === changesGen) $('status-scan').textContent = `Change scan failed: ${err.message}`;
  } finally {
    changesInFlight = false;
  }
}

function markerFor(state, pending) {
  if (state === 'differs') return ['differs', '● changes inside', 'Something below this folder was deleted, changed or added'];
  if (state === 'unreadable') return ['unreadable', '? unreadable', 'Part of this folder could not be read'];
  if (state === 'same') return ['same', '', 'No changes inside'];
  return pending ? ['pending', '…', 'Still scanning'] : ['', '', ''];
}

function setMarker(node, state, pending) {
  const [cls, text, title] = markerFor(state, pending);
  node.className = `below ${cls}`;
  node.textContent = text;
  node.title = title;
}

function applyChangeMarkers() {
  const compare = st.mode === 'compare';
  const pending = compare && !(st.scan && st.scan.done);
  for (const item of $('files').querySelectorAll('.item')) {
    const m = item.querySelector('.below');
    if (!m) continue;
    const state = compare ? st.changes.get(item.dataset.path) : undefined;
    setMarker(m, state, pending);
    item.classList.toggle('has-changes', state === 'differs');
  }
  for (const [p, n] of tree) {
    const m = n.row.querySelector('.below');
    if (!m) continue;
    const state = compare ? st.changes.get(p) : undefined;
    setMarker(m, state, pending);
    // Tree shows just a dot; the words are in the tooltip.
    if (state === 'differs') m.textContent = '●';
    n.row.classList.toggle('has-changes', state === 'differs');
  }
}

// ---------- change list ("Changes" tab, Next change) ----------

let changeListTimer = null;

async function loadChangeList() {
  changeListTimer = null;
  if (document.hidden) { resumeWhenVisible(); return; }
  if (st.mode !== 'compare' || !st.snap) return;
  const gen = changesGen;
  try {
    const body = await api('/api/change-list', { snap: st.snap });
    if (gen !== changesGen) return;
    st.changeList = body;
    renderChangeList();
    if (!body.done) changeListTimer = setTimeout(loadChangeList, 2000);
  } catch (err) {
    if (gen === changesGen) $('changes').replaceChildren(el('p', { class: 'tmsg error', text: err.message }));
  }
}

function countText(c) {
  const bits = [];
  if (c.deleted) bits.push(`${c.deleted} deleted`);
  if (c.changed) bits.push(`${c.changed} changed`);
  if (c.new) bits.push(`${c.new} new`);
  return bits.join(' · ');
}

function renderChangeList() {
  const box = $('changes');
  const tab = $('tab-changes');
  const cl = st.changeList;
  const compare = st.mode === 'compare';
  $('btn-next').hidden = !compare;
  tab.hidden = !compare;
  if (!compare) { box.replaceChildren(); return; }
  tab.textContent = cl ? `Changes (${cl.total}${cl.done ? '' : '…'})` : 'Changes';
  $('btn-next').disabled = !(cl && cl.items.length);
  if (!cl) { box.replaceChildren(el('p', { class: 'tmsg', text: 'Scanning…' })); return; }
  const items = cl.items.map((c) => {
    const parts = c.path ? c.path.split('/') : [];
    const name = parts.length ? parts[parts.length - 1] : 'NAS (top level)';
    const parent = parts.slice(0, -1).join(' / ');
    return el('div', {
      class: `chg${c.path === st.path ? ' current' : ''}`,
      title: `/NAS/${c.path}`,
      dataset: { path: c.path },
      onclick: () => navigate(c.path),
    },
    el('div', { class: 'chg-name' }, el('span', { class: 'icon', text: '📁' }), name),
    parent ? el('div', { class: 'chg-parent', text: parent }) : null,
    el('div', { class: 'chg-counts' },
      c.deleted ? el('span', { class: 'n-del', text: `${c.deleted} deleted` }) : null,
      c.changed ? el('span', { class: 'n-chg', text: `${c.changed} changed` }) : null,
      c.new ? el('span', { class: 'n-new', text: `${c.new} new` }) : null));
  });
  const head = el('p', { class: 'tmsg', text: cl.done
    ? (cl.items.length ? `${cl.total} folder${cl.total === 1 ? '' : 's'} with differences` : 'No differences found.')
    : 'Still scanning; more may appear…' });
  const more = cl.total > cl.items.length ? el('p', { class: 'tmsg', text: `…and ${cl.total - cl.items.length} more` }) : null;
  box.replaceChildren(...[head, ...items, more].filter(Boolean));
}

function markCurrentChange() {
  for (const n of $('changes').querySelectorAll('.chg')) n.classList.toggle('current', n.dataset.path === st.path);
}

// Next folder (in path order) after the current one that has differences; wraps around.
function nextChange() {
  const items = st.changeList ? st.changeList.items : [];
  if (!items.length) { flash('No differences found (yet).'); return; }
  const next = items.find((c) => c.path > st.path) || items[0];
  if (next.path === st.path && items.length === 1) { flash('This is the only folder with differences.'); return; }
  navigate(next.path);
}

function setSide(side) {
  st.side = side;
  localStorage.setItem('anamnesis.side', side);
  for (const b of document.querySelectorAll('[data-side]')) b.setAttribute('aria-selected', String(b.dataset.side === side));
  $('tree').hidden = side !== 'tree';
  $('changes').hidden = side !== 'changes';
}

function renderScanStatus() {
  const s = $('status-scan');
  if (st.mode !== 'compare') { s.textContent = ''; return; }
  const sc = st.scan;
  if (!sc) { s.textContent = 'Scanning for changes…'; return; }
  const n = sc.visited.toLocaleString();
  if (!sc.done) s.textContent = `Scanning for changes… ${n} entries checked`;
  else if (sc.incomplete) s.textContent = `Change scan stopped early after ${n} entries (F5 to retry)`;
  else { s.textContent = `Changes checked ${sc.finished.slice(11, 16)} · F5 to recheck`; s.title = `Change scan finished ${sc.finished} (${n} entries checked)`; }
}

// ---------- snapshot calendar ----------

// Snapshot names carry server-local date and time: autosnap_YYYY-MM-DD_HH:MM:SS_kind.
const snapDay = (s) => s.name.slice(9, 19);
const curSnap = () => st.snaps.find((s) => s.name === st.snap);
const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];

function renderSnapButton() {
  const s = curSnap();
  $('snap-text').textContent = s ? `${s.short} · ${s.kind} · ${s.age}` : `${st.snap} (no longer exists)`;
  $('snap-btn').title = s ? `${s.label}\n${s.name}` : 'This snapshot has been pruned by sanoid';
  const i = st.snaps.findIndex((x) => x.name === st.snap);
  $('btn-older').disabled = i < 0 || i >= st.snaps.length - 1;
  $('btn-newer').disabled = i <= 0;
}

function stepSnap(dir) {
  const i = st.snaps.findIndex((x) => x.name === st.snap);
  const next = st.snaps[i + dir];
  if (i < 0 || !next) return;
  pickSnap(next.name);
}

function pickSnap(name) {
  closeCal();
  if (name === st.snap) return;
  st.snap = name;
  resetAll();
}

function toggleCal() {
  if ($('snap-pop').hidden) openCal(); else closeCal();
}

function openCal() {
  const s = curSnap() || st.snaps[0];
  const d = snapDay(s);
  st.cal = { y: +d.slice(0, 4), m: +d.slice(5, 7) - 1, day: d };
  renderCal();
  $('snap-pop').hidden = false;
}

function closeCal() {
  $('snap-pop').hidden = true;
}

function renderCal() {
  const byDay = new Map();
  for (const s of st.snaps) {
    const d = snapDay(s);
    if (!byDay.has(d)) byDay.set(d, []);
    byDay.get(d).push(s);
  }
  const today = (st.snaps.find((s) => s.day === 'Today') || {}).name;
  const todayKey = today ? today.slice(9, 19) : null;
  const curDay = curSnap() ? snapDay(curSnap()) : null;
  const { y, m } = st.cal;
  const pad = (n) => String(n).padStart(2, '0');
  const key = (yy, mm, dd) => `${yy}-${pad(mm + 1)}-${pad(dd)}`;

  // Months that have snapshots bound the navigation.
  const months = [...byDay.keys()].map((d) => +d.slice(0, 4) * 12 + (+d.slice(5, 7) - 1));
  const lo = Math.min(...months), hi = Math.max(...months), here = y * 12 + m;
  const shift = (k) => { const t = here + k; st.cal.y = Math.floor(t / 12); st.cal.m = t % 12; renderCal(); };

  const head = el('div', { class: 'cal-head' },
    el('button', { type: 'button', text: '◀', disabled: here <= lo || undefined, onclick: (ev) => { ev.stopPropagation(); shift(-1); } }),
    el('strong', { text: `${MONTHS[m]} ${y}` }),
    el('button', { type: 'button', text: '▶', disabled: here >= hi || undefined, onclick: (ev) => { ev.stopPropagation(); shift(1); } }));

  const grid = el('div', { class: 'cal-grid' }, ['Su', 'Mo', 'Tu', 'We', 'Th', 'Fr', 'Sa'].map((w) => el('div', { class: 'cal-wd', text: w })));
  const first = new Date(Date.UTC(y, m, 1)).getUTCDay();
  const days = new Date(Date.UTC(y, m + 1, 0)).getUTCDate();
  for (let i = 0; i < first; i++) grid.append(el('div', { class: 'cal-blank' }));
  for (let d = 1; d <= days; d++) {
    const k = key(y, m, d);
    const snaps = byDay.get(k) || [];
    const kinds = new Set(snaps.map((s) => s.kind));
    const hourly = snaps.filter((s) => s.kind === 'hourly' || s.kind === 'frequently').length;
    const cls = ['cal-day'];
    if (snaps.length) cls.push('has');
    if (k === st.cal.day) cls.push('sel');
    if (k === curDay) cls.push('cur');
    if (k === todayKey) cls.push('today');
    grid.append(el('button', {
      type: 'button', class: cls.join(' '), disabled: !snaps.length || undefined,
      title: snaps.length ? `${snaps.length} snapshot${snaps.length === 1 ? '' : 's'}` : 'No snapshots',
      onclick: (ev) => { ev.stopPropagation(); st.cal.day = k; renderCal(); },
    },
    el('span', { class: 'cal-num', text: String(d) }),
    snaps.length ? el('span', { class: 'cal-marks' },
      kinds.has('weekly') || kinds.has('monthly') || kinds.has('yearly') ? el('span', { class: 'mk mk-weekly', title: 'weekly' }) : null,
      kinds.has('daily') ? el('span', { class: 'mk mk-daily', title: 'daily' }) : null,
      hourly ? el('span', { class: 'mk-count', text: String(hourly), title: `${hourly} hourly` }) : null) : null));
  }

  const daySnaps = (byDay.get(st.cal.day) || []).slice().sort((a, b) => (a.name < b.name ? -1 : 1));
  const dayTitle = daySnaps.length ? `${daySnaps[0].day} · ${st.cal.day}` : 'Pick a highlighted day';
  const times = el('div', { class: 'cal-times' }, daySnaps.map((s) => el('button', {
    type: 'button', class: `cal-time k-${s.kind}${s.name === st.snap ? ' cur' : ''}`,
    title: `${s.label} · ${s.age}`,
    onclick: (ev) => { ev.stopPropagation(); pickSnap(s.name); },
  }, s.time, s.kind !== 'hourly' ? el('span', { class: 'ct-kind', text: s.kind }) : null)));

  const foot = el('div', { class: 'cal-foot' },
    el('span', { class: 'legend' }, el('span', { class: 'mk mk-daily' }), ' daily ', el('span', { class: 'mk mk-weekly' }), ' weekly ', el('span', { class: 'mk-count', text: 'n' }), ' hourly'),
    el('button', { type: 'button', text: 'Newest', onclick: (ev) => { ev.stopPropagation(); pickSnap(st.snaps[0].name); } }));

  $('snap-pop').replaceChildren(head, grid, el('div', { class: 'cal-daytitle', text: dayTitle }), times, foot);
}

// ---------- controls ----------

function syncControls() {
  for (const b of document.querySelectorAll('[data-mode]')) b.setAttribute('aria-pressed', String(b.dataset.mode === st.mode));
  for (const b of document.querySelectorAll('[data-view]')) b.setAttribute('aria-pressed', String(b.dataset.view === st.view));
  $('only-wrap').hidden = st.mode !== 'compare';
  $('only-changes').checked = st.only;
  renderSnapButton();
  if (st.mode !== 'compare' && st.side === 'changes') setSide('tree');
  renderChangeList();
}

function wire() {
  $('btn-back').addEventListener('click', () => history.back());
  $('btn-fwd').addEventListener('click', () => history.forward());
  $('btn-up').addEventListener('click', () => st.path && navigate(parentOf(st.path)));
  $('pathbar').addEventListener('click', (ev) => { if (ev.target === $('pathbar')) editPath(); });
  $('filter').addEventListener('input', (ev) => { st.filter = ev.target.value.toLowerCase(); if (st.list) renderFiles(); });
  $('snap-btn').addEventListener('click', (ev) => { ev.stopPropagation(); toggleCal(); });
  $('btn-older').addEventListener('click', () => stepSnap(1));
  $('btn-newer').addEventListener('click', () => stepSnap(-1));
  document.addEventListener('click', (ev) => { if (!ev.target.closest('.snap-pick')) closeCal(); });
  for (const b of document.querySelectorAll('[data-mode]')) {
    b.addEventListener('click', () => { if (st.mode !== b.dataset.mode) { st.mode = b.dataset.mode; resetAll(); } });
  }
  for (const b of document.querySelectorAll('[data-view]')) {
    b.addEventListener('click', () => {
      st.view = b.dataset.view;
      localStorage.setItem('anamnesis.view', st.view);
      syncControls();
      if (st.list) renderFiles();
    });
  }
  $('btn-next').addEventListener('click', nextChange);
  $('btn-restore').addEventListener('click', () => startRestore(selectedEntries()));
  // After a restore finishes, show the new state and rescan for changes.
  Anamnesis.onJobDone(() => { if (st.mode === 'compare') refresh(); });
  for (const b of document.querySelectorAll('[data-side]')) b.addEventListener('click', () => setSide(b.dataset.side));
  $('only-changes').addEventListener('change', (ev) => {
    st.only = ev.target.checked;
    localStorage.setItem('anamnesis.only', st.only ? '1' : '');
    if (st.list) renderFiles();
  });
  window.addEventListener('popstate', () => { const old = `${st.snap}|${st.mode}`; readUrl(); if (old !== `${st.snap}|${st.mode}`) { cache.clear(); clearChanges(); syncControls(); buildTree(); } load(); });

  const files = $('files');
  files.addEventListener('click', (ev) => {
    const item = ev.target.closest('.item');
    files.focus({ preventScroll: true });
    if (!item) { if (ev.target.closest('th')) return; selectOnly(null); return; }
    const name = item.dataset.name;
    if (ev.shiftKey) selectRange(name);
    else if (ev.ctrlKey || ev.metaKey) {
      st.sel.has(name) ? st.sel.delete(name) : st.sel.add(name);
      st.anchor = name; st.cursor = name;
      updateSelectionClasses();
    } else selectOnly(name);
  });
  files.addEventListener('dblclick', (ev) => {
    const item = ev.target.closest('.item');
    if (item) openEntry(entryByName(item.dataset.name));
  });
  files.addEventListener('contextmenu', (ev) => {
    ev.preventDefault();
    const item = ev.target.closest('.item');
    if (!item) { showMenu(ev.clientX, ev.clientY, menuForBackground()); return; }
    const name = item.dataset.name;
    if (!st.sel.has(name)) selectOnly(name);
    showMenu(ev.clientX, ev.clientY, menuFor(selectedEntries()));
  });
  document.addEventListener('click', (ev) => { if (!ev.target.closest('#ctxmenu')) hideMenu(); });
  document.addEventListener('scroll', hideMenu, true);
  document.addEventListener('keydown', onKey);
}

function gridColumns() {
  const tiles = $('files').querySelectorAll('.tile');
  if (tiles.length < 2) return 1;
  const top = tiles[0].offsetTop;
  let n = 0;
  for (const t of tiles) { if (t.offsetTop !== top) break; n++; }
  return Math.max(1, n);
}

function onKey(ev) {
  const t = ev.target;
  // Let text boxes and dropdowns keep their keys; checkboxes and buttons don't need them.
  const typing = (t instanceof HTMLInputElement && !['checkbox', 'radio', 'button'].includes(t.type))
    || t instanceof HTMLSelectElement || t instanceof HTMLTextAreaElement;
  if (typing) return;
  if (ev.key === 'Escape') { if (!$('snap-pop').hidden) { closeCal(); return; } hideMenu(); selectOnly(null); return; }
  if (ev.key === '[') { stepSnap(1); ev.preventDefault(); return; }
  if (ev.key === ']') { stepSnap(-1); ev.preventDefault(); return; }
  if (ev.altKey && ev.key === 'ArrowLeft') { history.back(); ev.preventDefault(); return; }
  if (ev.altKey && ev.key === 'ArrowRight') { history.forward(); ev.preventDefault(); return; }
  if ((ev.altKey && ev.key === 'ArrowUp') || ev.key === 'Backspace') {
    if (st.path) navigate(parentOf(st.path));
    ev.preventDefault(); return;
  }
  if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === 'a') { selectAll(); ev.preventDefault(); return; }
  if (ev.key === 'F5') { refresh(); ev.preventDefault(); return; }
  if ((ev.key === 'n' || ev.key === 'N') && !ev.ctrlKey && !ev.metaKey && !ev.altKey && st.mode === 'compare') { nextChange(); ev.preventDefault(); return; }
  if (ev.key === 'Enter') {
    const sel = selectedEntries();
    if (sel.length === 1) openEntry(sel[0]);
    ev.preventDefault(); return;
  }
  const step = { ArrowDown: 1, ArrowUp: -1 }[ev.key]
    ?? (st.view === 'icons' ? { ArrowRight: 1, ArrowLeft: -1 }[ev.key] : undefined);
  if (step !== undefined && st.visible.length) {
    const names = st.visible.map((e) => e.name);
    const mult = st.view === 'icons' && (ev.key === 'ArrowDown' || ev.key === 'ArrowUp') ? gridColumns() : 1;
    let i = names.indexOf(st.cursor);
    i = i < 0 ? 0 : Math.min(names.length - 1, Math.max(0, i + step * mult));
    if (ev.shiftKey) selectRange(names[i]); else selectOnly(names[i]);
    const node = $('files').querySelector(`.item.cursor`);
    if (node) node.scrollIntoView({ block: 'nearest' });
    ev.preventDefault();
  }
}

// ---------- start ----------

async function init() {
  st.only = localStorage.getItem('anamnesis.only') === '1';
  readUrl();
  wire();
  try {
    st.snaps = await api('/api/snapshots', {});
  } catch (err) {
    $('files').replaceChildren(el('p', { class: 'msg error', text: err.message }));
    return;
  }
  if (!st.snaps.length) {
    $('files').replaceChildren(el('p', { class: 'msg', text: 'No snapshots found.' }));
    return;
  }
  if (!st.snap) st.snap = st.snaps[0].name;
  history.replaceState(null, '', urlFor());
  setSide(st.side);
  syncControls();
  buildTree();
  load();
  $('files').focus({ preventScroll: true });
}

init();
