// Activity tab: the Samba delete log, the restore log, and "Where did this go?".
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
      else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
      else e.setAttribute(k, v === true ? '' : v);
    }
    for (const c of kids.flat()) if (c !== null && c !== undefined && c !== false) e.append(c instanceof Node ? c : String(c));
    return e;
  }

  const OPS = { unlinkat: 'Deleted', renameat: 'Renamed', mkdirat: 'New folder' };
  const st = { data: null, show: 'log' };

  async function load() {
    $('files').replaceChildren(el('p', { class: 'msg', text: 'Loading…' }));
    try {
      const r = await fetch(abs(`/api/activity?${qs({ days: $('f-days').value })}`), { headers: { Accept: 'application/json' } });
      const body = await r.json();
      if (!r.ok) throw new Error(body.error || r.statusText);
      st.data = body;
      render();
    } catch (e) {
      $('files').replaceChildren(el('p', { class: 'msg error', text: e.message }));
    }
  }

  function filtered() {
    const path = $('f-path').value.toLowerCase();
    const op = $('f-op').value;
    const from = $('f-from').value;   // yyyy-mm-dd, compared with the server-local time string
    const to = $('f-to').value;
    return st.data.events.filter((e) =>
      (!op || e.op === op)
      && (!path || e.paths.some((p) => p.toLowerCase().includes(path)))
      && (!from || e.time.slice(0, 10) >= from)
      && (!to || e.time.slice(0, 10) <= to));
  }

  function render() {
    for (const b of document.querySelectorAll('[data-show]')) b.setAttribute('aria-pressed', String(b.dataset.show === st.show));
    $('log-filters').hidden = st.show !== 'log';
    if (!st.data) return;
    const banners = st.data.error ? [el('p', { class: 'banner warn', text: `Could not read the delete log: ${st.data.error}` })] : [];
    $('files').replaceChildren(...banners, st.show === 'log' ? logTable() : restoreTable());
  }

  function pathCell(e) {
    if (e.op === 'renameat' && e.paths.length >= 2) {
      return el('td', { class: 'path' }, el('span', { text: e.paths[0] }), el('span', { class: 'arrow-to', text: ' → ' }), el('span', { text: e.paths[1] }));
    }
    return el('td', { class: 'path', text: e.paths.join(' | ') });
  }

  function logTable() {
    const rows = filtered();
    $('status-left').textContent = `${rows.length} of ${st.data.events.length} events in the last ${st.data.days} days${st.data.total > st.data.events.length ? ` (newest ${st.data.events.length} loaded)` : ''}`;
    if (!rows.length) return el('p', { class: 'msg', text: st.data.events.length ? 'Nothing matches the filters.' : 'No deletes, renames or new folders logged in this period.' });
    return el('table', { class: 'details log' },
      el('thead', null, el('tr', null, ['Time', 'User', 'Machine', 'Action', 'Path', ''].map((h) => el('th', { text: h })))),
      el('tbody', null, rows.map((e) => el('tr', { class: `item op-${e.op}${e.result === 'ok' ? '' : ' failed'}` },
        el('td', { class: 't', text: e.time }),
        el('td', { text: e.user }),
        el('td', { title: e.ip, text: e.machine }),
        el('td', null, el('span', { class: 'badge', text: (OPS[e.op] || e.op) + (e.result === 'ok' ? '' : ` (${e.result})`) })),
        pathCell(e),
        el('td', null, (e.op === 'unlinkat' || e.op === 'renameat') && e.rel[0]
          ? el('button', { type: 'button', class: 'find', text: 'Find it', title: 'Look in the recycle bin and the snapshots', onclick: () => where(e.rel[0]) })
          : null)))));
  }

  function restoreTable() {
    const rows = st.data.restores;
    $('status-left').textContent = `${rows.length} restore${rows.length === 1 ? '' : 's'} logged (newest first)`;
    if (!rows.length) return el('p', { class: 'msg', text: 'Nothing has been restored yet.' });
    return el('table', { class: 'details log' },
      el('thead', null, el('tr', null, ['Time', 'Who', 'From', 'To', 'Result'].map((h) => el('th', { text: h })))),
      el('tbody', null, rows.map((r) => {
        const bits = [];
        if (r.restored) bits.push(`${r.restored} restored`);
        if (r.alongside) bits.push(`${r.alongside} alongside`);
        if (r.already) bits.push(`${r.already} already there`);
        if (r.deleted) bits.push(`${r.deleted} deleted for good`);
        if (r.failed) bits.push(`${r.failed} failed`);
        if (r.bytes) bits.push(Anamnesis.fmtSize(r.bytes));
        return el('tr', { class: `item${r.result === 'ok' ? '' : ' failed'}`, title: (r.notes || []).join('\n') },
          el('td', { class: 't', text: r.time }),
          el('td', { title: r.ip }, `${r.user} @ ${r.host || r.ip}`),
          el('td', { class: 'path' }, el('span', { class: 'badge', text: r.kind === 'recycle' ? 'bin' : r.kind === 'delete' ? 'bin · deleted' : 'snapshot' }), ' ', r.source),
          el('td', { class: 'path', text: r.kind === 'delete' ? '(deleted permanently)' : r.target }),
          el('td', { class: r.result === 'ok' ? 'good' : 'bad' }, r.result === 'ok' ? '✓ ' : '⚠ ', bits.join(' · ') || r.result, r.error ? el('div', { class: 'jr-err', text: r.error }) : null));
      })));
  }

  // ---------- Where did this go? ----------

  function explorerLink(snap, path) {
    const i = path.lastIndexOf('/');
    const parent = i < 0 ? '' : path.slice(0, i);
    const name = i < 0 ? path : path.slice(i + 1);
    return `/explore?${qs({ mode: 'compare', snap, path: parent, select: name })}`;
  }

  async function where(q) {
    $('where-q').value = q;
    const box = $('where-results');
    box.hidden = false;
    box.replaceChildren(el('p', { class: 'msg', text: 'Searching…' }));
    history.replaceState(null, '', `/activity?${qs({ where: q })}`);
    let d;
    try {
      const r = await fetch(abs(`/api/where?${qs({ q })}`), { headers: { Accept: 'application/json' } });
      d = await r.json();
      if (!r.ok) throw new Error(d.error || r.statusText);
    } catch (e) {
      box.replaceChildren(el('p', { class: 'msg error', text: e.message }));
      return;
    }
    const close = el('button', { type: 'button', class: 'job-x', text: '×', title: 'Close', onclick: () => { box.hidden = true; history.replaceState(null, '', '/activity'); } });
    const parts = [el('div', { class: 'wr-head' }, el('strong', { text: `Results for "${d.query}"` }), close)];
    if (d.log_error) parts.push(el('p', { class: 'banner warn', text: `Delete log unavailable: ${d.log_error}` }));

    const findings = [];
    for (const b of d.bin) {
      findings.push(el('li', { class: 'found good' },
        el('span', { text: '🗑 In the recycle bin: ' }), el('strong', { text: `/NAS/${b.original}` }),
        b.version ? el('span', { class: 'badge', text: `copy #${b.version}` }) : null,
        el('span', { class: 't', text: ` deleted ${b.deleted} · ${Anamnesis.fmtSize(b.size)} ` }),
        el('a', { href: `/recycle?${qs({ focus: b.bin_path })}`, text: 'show in recycle bin →' })));
    }
    for (const p of d.places) {
      const live = p.live ? el('span', { class: 'good', text: ' exists on the NAS now' }) : el('span', { class: 'bad', text: ' missing from the NAS now' });
      const snap = p.newest_snapshot
        ? [el('span', { text: ` · in ${p.snapshots_with_it} of ${d.snapshots_total} snapshots, newest ${p.newest_snapshot.label} ` }),
          el('a', { href: explorerLink(p.newest_snapshot.name, p.path), text: 'open in that snapshot →' })]
        : [el('span', { class: 't', text: ' · not in any current snapshot' })];
      findings.push(el('li', { class: `found${p.newest_snapshot || p.live ? ' good' : ''}` },
        el('span', { text: '📁 ' }), el('strong', { text: `/NAS/${p.path}` }), live, ...snap));
    }
    if (!findings.length) {
      findings.push(el('li', { class: 'found', text: d.exact
        ? 'Not in the recycle bin, the delete log or any snapshot.'
        : 'No log entry or recycle-bin item has that in its name. For files deleted before logging started, search with the full path (e.g. Media/Video/…/file.mkv) to check the snapshots.' }));
    }
    parts.push(el('ul', { class: 'found-list' }, findings));
    if (d.history.length) {
      parts.push(el('details', { open: d.history.length <= 5 || undefined },
        el('summary', { text: `Delete-log history (${d.history.length})` }),
        el('ul', { class: 'hist' }, d.history.map((e) => el('li', null,
          el('span', { class: 't', text: `${e.time} ` }),
          el('span', { class: 'badge', text: OPS[e.op] || e.op }), ' ',
          el('span', { text: e.paths.join(' → ') }),
          el('span', { class: 't', text: ` by ${e.user} @ ${e.machine} (${e.ip})` }))))));
    }
    box.replaceChildren(...parts);
  }

  function wire() {
    $('where-form').addEventListener('submit', (ev) => { ev.preventDefault(); const q = $('where-q').value.trim(); if (q) where(q); });
    for (const id of ['f-path', 'f-op', 'f-from', 'f-to']) $(id).addEventListener('input', render);
    $('f-days').addEventListener('change', load);
    $('btn-refresh').addEventListener('click', load);
    for (const b of document.querySelectorAll('[data-show]')) b.addEventListener('click', () => { st.show = b.dataset.show; render(); });
    Anamnesis.onJobDone(load);
  }

  wire();
  render();
  load();
  const q = new URLSearchParams(location.search).get('where');
  if (q) where(q);
})();
