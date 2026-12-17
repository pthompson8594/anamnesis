// Recycle bin tab: everything under .recycle/<user>/, joined with the delete log.
'use strict';

(() => {
  const $ = (id) => document.getElementById(id);
  const abs = (u) => new URL(u, location.origin).href;
  const qs = (o) => new URLSearchParams(o).toString();

  function el(tag, props, ...kids) {
    const e = document.createElement(tag);
    for (const [k, v] of Object.entries(props || {})) {
      if (v === undefined || v === null || v === false) continue;
      if (k === 'class') e.className = v;
      else if (k === 'text') e.textContent = v;
      else if (k === 'dataset') Object.assign(e.dataset, v);
      else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
      else e.setAttribute(k, v === true ? '' : v);
    }
    for (const c of kids.flat()) if (c !== null && c !== undefined && c !== false) e.append(c instanceof Node ? c : String(c));
    return e;
  }

  const st = {
    data: null,
    visible: [],
    sel: new Set(),        // bin_path
    anchor: null,
    sort: { key: 'deleted', dir: -1 },
    filter: '',
    focus: new URLSearchParams(location.search).get('focus'),
  };

  const COLS = [
    { key: 'name', label: 'Name' },
    { key: 'folder', label: 'Original folder' },
    { key: 'size', label: 'Size', cls: 'num' },
    { key: 'deleted', label: 'Deleted' },
    { key: 'by', label: 'Deleted by' },
    { key: 'days', label: 'Days left', cls: 'num' },
    { key: 'act', label: '' },
  ];

  function sortValue(i, key) {
    switch (key) {
      case 'name': return i.name.toLowerCase();
      case 'folder': return i.folder.toLowerCase();
      case 'size': return i.size;
      case 'by': return i.by ? `${i.by.user} ${i.by.machine}`.toLowerCase() : '~';
      case 'days': return i.days_left ?? 1e9;
      default: return i.deleted_epoch ?? 0;
    }
  }

  async function load() {
    $('files').replaceChildren(el('p', { class: 'msg', text: 'Loading…' }));
    try {
      const r = await fetch(abs('/api/recycle'), { headers: { Accept: 'application/json' } });
      const body = await r.json();
      if (!r.ok) throw new Error(body.error || r.statusText);
      st.data = body;
      // Versions: how many bin entries share an original path.
      const counts = new Map();
      for (const i of body.items) counts.set(i.original, (counts.get(i.original) || 0) + 1);
      for (const i of body.items) i.versions = counts.get(i.original);
      const keep = new Set(body.items.map((i) => i.bin_path));
      for (const p of [...st.sel]) if (!keep.has(p)) st.sel.delete(p);
      if (st.focus) { st.sel = new Set([st.focus]); st.anchor = st.focus; }
      render();
      if (st.focus) {
        const row = $('files').querySelector('.item.selected');
        if (row) row.scrollIntoView({ block: 'center' });
        else flash('That item is no longer in the recycle bin.');
        st.focus = null;
      }
    } catch (e) {
      $('files').replaceChildren(el('p', { class: 'msg error', text: e.message }));
    }
  }

  function render() {
    const d = st.data;
    const f = st.filter;
    st.visible = d.items.filter((i) => !f
      || i.original.toLowerCase().includes(f)
      || (i.by && `${i.by.user} ${i.by.machine} ${i.by.ip}`.toLowerCase().includes(f)));
    const { key, dir } = st.sort;
    st.visible.sort((a, b) => {
      const x = sortValue(a, key), y = sortValue(b, key);
      return x < y ? -dir : x > y ? dir : a.bin_path < b.bin_path ? -1 : 1;
    });
    const banners = [];
    if (d.log_error) banners.push(el('p', { class: 'banner warn', text: `Delete log unavailable, so "Deleted by" is empty: ${d.log_error}` }));
    if (d.truncated) banners.push(el('p', { class: 'banner warn', text: 'The recycle bin is very large; only the first 20,000 items are shown.' }));
    let body;
    if (!d.items.length) body = el('p', { class: 'msg', text: 'The recycle bin is empty.' });
    else if (!st.visible.length) body = el('p', { class: 'msg', text: 'Nothing matches the filter.' });
    else body = table();
    $('files').replaceChildren(...banners, body);
    status();
  }

  function table() {
    const allSel = st.visible.length && st.visible.every((i) => st.sel.has(i.bin_path));
    const head = el('tr', null,
      el('th', { class: 'chk' }, el('input', {
        type: 'checkbox', title: 'Select all', checked: allSel || undefined,
        onclick: (ev) => { ev.stopPropagation(); st.sel = ev.target.checked ? new Set(st.visible.map((i) => i.bin_path)) : new Set(); render(); },
      })),
      COLS.map((c) => {
        const active = st.sort.key === c.key;
        return el('th', {
          class: [c.cls, active ? 'sorted' : ''].filter(Boolean).join(' '),
          onclick: c.key === 'act' ? undefined : () => { st.sort = { key: c.key, dir: active ? -st.sort.dir : (c.key === 'deleted' ? -1 : 1) }; render(); },
        }, c.label, active ? el('span', { class: 'arrow', text: st.sort.dir > 0 ? ' ▲' : ' ▼' }) : null);
      }));
    const rows = st.visible.map((i) => {
      const sel = st.sel.has(i.bin_path);
      const days = i.days_left;
      const dl = `/download-bin?${qs({ path: i.bin_path })}`;
      return el('tr', { class: `item${sel ? ' selected' : ''}`, dataset: { path: i.bin_path }, title: `/NAS/${i.original}` },
        el('td', { class: 'chk' }, el('input', { type: 'checkbox', checked: sel || undefined, tabindex: '-1' })),
        el('td', { class: 'name' },
          el('span', { class: 'fname', text: i.name }),
          i.version ? el('span', { class: 'badge', title: `Samba named this "Copy #${i.version} of …" because an earlier deleted copy was already in the bin`, text: `copy #${i.version}` }) : null,
          !i.version && i.versions > 1 ? el('span', { class: 'badge', text: `${i.versions} versions` }) : null,
          i.live_exists ? el('span', { class: 'fnote', title: 'Restoring puts this next to the current file, never over it', text: 'exists again now' }) : null),
        el('td', { class: 't', text: i.folder ? `/NAS/${i.folder}` : '/NAS' }),
        el('td', { class: 'num', text: i.kind === 'file' ? Anamnesis.fmtSize(i.size) : (i.kind === 'link' ? 'link' : '') }),
        el('td', { class: 't', text: i.deleted }),
        el('td', { class: 't', title: i.by ? `${i.by.ip} at ${i.by.time}` : 'No matching entry in the delete log' }, i.by ? `${i.by.user} @ ${i.by.machine}` : '—'),
        el('td', { class: `num${days !== null && days <= 3 ? ' soon' : ''}`, title: 'Days until recycle-clean deletes it for good', text: days === null ? '' : days <= 0 ? 'today' : String(days) }),
        el('td', { class: 'act' }, i.kind === 'file' ? [
          el('a', { href: `${dl}&inline=1`, target: '_blank', rel: 'noopener', text: 'open' }), ' ',
          el('a', { href: dl, text: 'download' }),
        ] : null));
    });
    return el('table', { class: 'details bin' }, el('thead', null, head), el('tbody', null, rows));
  }

  function selected() {
    return st.data ? st.data.items.filter((i) => st.sel.has(i.bin_path)) : [];
  }

  function status() {
    const d = st.data;
    const total = d.items.reduce((s, i) => s + i.size, 0);
    const parts = [`${d.items.length} item${d.items.length === 1 ? '' : 's'} (${Anamnesis.fmtSize(total)})`];
    if (st.visible.length !== d.items.length) parts.push(`${st.visible.length} shown`);
    const sel = selected();
    if (sel.length) parts.push(`${sel.length} selected (${Anamnesis.fmtSize(sel.reduce((s, i) => s + i.size, 0))})`);
    parts.push(`kept ${d.retention_days} days after deletion`);
    $('status-left').textContent = parts.join(' · ');
    $('btn-restore').disabled = sel.length === 0;
    $('btn-delete').disabled = sel.length === 0;
    $('btn-empty').disabled = d.items.length === 0;
  }

  let flashTimer;
  function flash(msg) {
    $('status-left').textContent = msg;
    clearTimeout(flashTimer);
    flashTimer = setTimeout(() => st.data && status(), 4000);
  }

  function restore(items) {
    if (!items.length) return;
    const byOrig = new Map();
    for (const i of items) byOrig.set(i.original, (byOrig.get(i.original) || 0) + 1);
    Anamnesis.confirmRestore({
      kind: 'recycle',
      paths: items.map((i) => i.bin_path),
      title: `Put back ${items.length} item${items.length === 1 ? '' : 's'} from the recycle bin?`,
      items: items.map((i) => ({
        label: i.name + (i.version ? ` (copy #${i.version})` : ''),
        detail: `to /NAS/${i.original}${i.kind === 'file' ? ` · ${Anamnesis.fmtSize(i.size)}` : ''}`,
        warn: i.live_exists ? 'a file with this name exists now: this one goes alongside it'
          : byOrig.get(i.original) > 1 ? 'several versions selected: the first takes the name, the others go alongside' : null,
      })),
      note: 'Items are moved back out of the bin. Nothing is ever overwritten: if the name is taken, the item is placed next to it as "name (restored <date time>)".',
    });
  }

  function del(items, all) {
    if (!items.length) return;
    const bytes = items.reduce((s, i) => s + i.size, 0);
    const n = `${items.length} item${items.length === 1 ? '' : 's'}`;
    Anamnesis.confirmDelete({
      paths: items.map((i) => i.bin_path),
      title: all ? `Empty the recycle bin: delete all ${n} (${Anamnesis.fmtSize(bytes)}) for good?`
        : `Delete ${n} (${Anamnesis.fmtSize(bytes)}) for good?`,
      items: items.map((i) => ({
        label: i.name + (i.version ? ` (copy #${i.version})` : ''),
        detail: `was /NAS/${i.original}${i.kind === 'file' ? ` · ${Anamnesis.fmtSize(i.size)}` : ''}${i.by ? ` · deleted by ${i.by.user} @ ${i.by.machine}` : ''}`,
      })),
      typeWord: all ? 'empty' : null,
      note: 'This cannot be undone from the recycle bin. Copies may still be in older snapshots, '
        + 'and ZFS frees the disk space only once those snapshots expire too. The deletion is recorded in the log with your name.',
    });
  }

  function wire() {
    $('filter').addEventListener('input', (ev) => { st.filter = ev.target.value.toLowerCase(); if (st.data) render(); });
    $('btn-refresh').addEventListener('click', load);
    $('btn-restore').addEventListener('click', () => restore(selected()));
    $('btn-delete').addEventListener('click', () => del(selected(), false));
    $('btn-empty').addEventListener('click', () => del(st.data ? st.data.items : [], true));
    Anamnesis.onJobDone((j) => { if (j.kind === 'recycle' || j.kind === 'delete') load(); });
    const files = $('files');
    files.addEventListener('click', (ev) => {
      if (ev.target.closest('a') || ev.target.closest('th')) return;
      const row = ev.target.closest('.item');
      if (!row) return;
      const p = row.dataset.path;
      if (ev.shiftKey && st.anchor) {
        const names = st.visible.map((i) => i.bin_path);
        const [a, b] = [names.indexOf(st.anchor), names.indexOf(p)].sort((x, y) => x - y);
        for (const n of names.slice(a, b + 1)) st.sel.add(n);
      } else if (ev.ctrlKey || ev.metaKey || ev.target.closest('.chk')) {
        st.sel.has(p) ? st.sel.delete(p) : st.sel.add(p);
        st.anchor = p;
      } else {
        st.sel = new Set([p]); st.anchor = p;
      }
      render();
    });
    files.addEventListener('dblclick', (ev) => {
      const row = ev.target.closest('.item');
      const i = row && st.data.items.find((x) => x.bin_path === row.dataset.path);
      if (i && i.kind === 'file') window.open(abs(`/download-bin?${qs({ path: i.bin_path, inline: '1' })}`), '_blank', 'noopener');
    });
    files.addEventListener('contextmenu', (ev) => {
      const row = ev.target.closest('.item');
      if (!row) return;
      ev.preventDefault();
      if (!st.sel.has(row.dataset.path)) { st.sel = new Set([row.dataset.path]); st.anchor = row.dataset.path; render(); }
      const sel = selected();
      const one = sel.length === 1 ? sel[0] : null;
      const items = [
        { label: sel.length > 1 ? `Restore ${sel.length} items…` : 'Restore…', run: () => restore(sel) },
        '-',
        { label: 'Open (preview)', disabled: !(one && one.kind === 'file'), run: () => window.open(abs(`/download-bin?${qs({ path: one.bin_path, inline: '1' })}`), '_blank', 'noopener') },
        { label: 'Download', disabled: !(one && one.kind === 'file'), run: () => { location.href = abs(`/download-bin?${qs({ path: one.bin_path })}`); } },
        { label: 'History of this file…', disabled: !one, run: () => { location.href = `/activity?${qs({ where: one.original })}`; } },
        '-',
        { label: sel.length > 1 ? `Delete ${sel.length} items permanently…` : 'Delete permanently…', danger: true, run: () => del(sel, false) },
      ];
      showMenu(ev.clientX, ev.clientY, items);
    });
    document.addEventListener('click', (ev) => { if (!ev.target.closest('#ctxmenu')) $('ctxmenu').hidden = true; });
    document.addEventListener('keydown', (ev) => {
      const t = ev.target;
      if (t instanceof HTMLInputElement && t.type !== 'checkbox') return;
      if (ev.key === 'F5') { ev.preventDefault(); load(); }
      else if (ev.key === 'Escape') { $('ctxmenu').hidden = true; st.sel.clear(); if (st.data) render(); }
      else if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === 'a') { ev.preventDefault(); st.sel = new Set(st.visible.map((i) => i.bin_path)); render(); }
      else if (ev.key === 'Enter' && st.sel.size) { ev.preventDefault(); restore(selected()); }
      else if (ev.key === 'Delete' && st.sel.size) { ev.preventDefault(); del(selected(), false); }
    });
  }

  function showMenu(x, y, items) {
    const m = $('ctxmenu');
    m.replaceChildren(...items.map((it) => it === '-' ? el('li', { class: 'sep' })
      : el('li', { class: [it.disabled ? 'disabled' : '', it.danger ? 'danger' : ''].filter(Boolean).join(' '), onclick: it.disabled ? undefined : () => { m.hidden = true; it.run(); } }, it.label)));
    m.hidden = false;
    const r = m.getBoundingClientRect();
    m.style.left = `${Math.min(x, innerWidth - r.width - 4)}px`;
    m.style.top = `${Math.min(y, innerHeight - r.height - 4)}px`;
  }

  wire();
  load();
})();
