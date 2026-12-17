// Shared by every page: the restore confirmation dialog and the job panel
// (bottom right) that shows restore progress. Plain JS; names from the NAS
// are always set with textContent.
'use strict';

// ---------- theme (runs in <head>, before the page is drawn) ----------
(() => {
  const KEY = 'anamnesis.theme';            // 'auto' | 'light' | 'dark'
  const media = matchMedia('(prefers-color-scheme: dark)');
  const pref = () => localStorage.getItem(KEY) || 'auto';
  const apply = () => {
    const p = pref();
    document.documentElement.dataset.theme = p === 'auto' ? (media.matches ? 'dark' : 'light') : p;
  };
  apply();
  media.addEventListener('change', apply);
  const LABEL = { auto: '🌓 Auto', light: '☀️ Light', dark: '🌙 Dark' };
  const NEXT = { auto: 'light', light: 'dark', dark: 'auto' };
  document.addEventListener('DOMContentLoaded', () => {
    const b = document.getElementById('theme-btn');
    if (!b) return;
    const show = () => { b.textContent = LABEL[pref()]; b.title = `Theme: ${pref()} (click to change)`; };
    show();
    b.addEventListener('click', () => { localStorage.setItem(KEY, NEXT[pref()]); apply(); show(); });
  });
})();

(() => {
  const abs = (u) => new URL(u, location.origin).href;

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

  function fmtSize(n) {
    const u = ['B', 'KB', 'MB', 'GB', 'TB'];
    let v = n, i = 0;
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
    return i === 0 ? `${n} B` : `${v.toFixed(1)} ${u[i]}`;
  }

  // ---------- confirm dialog ----------

  /**
   * Asks, then submits a restore. opts: { kind: 'snapshot'|'recycle', snap, paths,
   * title, items: [{label, detail, warn}], note }.
   */
  function confirmRestore(opts) {
    confirmJob({
      ...opts,
      url: '/api/restore',
      body: { kind: opts.kind, snap: opts.snap || '', paths: opts.paths },
      go: 'Restore',
      note: opts.note || 'Nothing is ever overwritten: if something with the same name is there now, the restored copy is placed next to it as "name (restored <date time>)".',
    });
  }

  /**
   * Asks, then permanently deletes recycle-bin items. opts: { paths, title,
   * items, note, typeWord } — with typeWord the user must type it to enable the button.
   */
  function confirmDelete(opts) {
    confirmJob({ ...opts, url: '/api/recycle/delete', body: { paths: opts.paths }, go: 'Delete permanently', danger: true });
  }

  function confirmJob(opts) {
    const dlg = el('dialog', { class: `restore-dlg${opts.danger ? ' danger' : ''}` });
    const shown = opts.items.slice(0, 12);
    const list = el('ul', { class: 'restore-list' }, shown.map((it) => el('li', null,
      el('span', { class: 'rl-name', text: it.label }),
      it.detail ? el('span', { class: 'rl-detail', text: it.detail }) : null,
      it.warn ? el('span', { class: 'rl-warn', text: it.warn }) : null)));
    if (opts.items.length > shown.length) list.append(el('li', { class: 'rl-more', text: `…and ${opts.items.length - shown.length} more` }));
    const err = el('p', { class: 'restore-err', hidden: true });
    const go = el('button', { type: 'button', class: opts.danger ? 'danger' : 'primary', text: opts.go });
    const cancel = el('button', { type: 'button', text: 'Cancel', onclick: () => dlg.close() });
    let typed = null;
    if (opts.typeWord) {
      go.disabled = true;
      typed = el('input', {
        type: 'text', class: 'type-confirm', autocomplete: 'off', spellcheck: 'false', placeholder: opts.typeWord,
        oninput: (ev) => { go.disabled = ev.target.value.trim().toLowerCase() !== opts.typeWord; },
      });
    }
    dlg.append(
      el('h3', { text: opts.title }),
      list,
      el('p', { class: 'restore-note', text: opts.note }),
      typed ? el('label', { class: 'type-label' }, `Type “${opts.typeWord}” to confirm: `, typed) : null,
      err,
      el('div', { class: 'restore-actions' }, cancel, go),
    );
    go.addEventListener('click', async () => {
      go.disabled = true; go.textContent = 'Starting…';
      try {
        const r = await fetch(abs(opts.url), {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
          body: JSON.stringify(opts.body),
        });
        const body = await r.json().catch(() => ({}));
        if (!r.ok) throw new Error(body.error || `${r.status} ${r.statusText}`);
        dlg.close();
        track(body);
      } catch (e) {
        err.hidden = false; err.textContent = e.message;
        go.disabled = false; go.textContent = opts.go;
      }
    });
    dlg.addEventListener('close', () => dlg.remove());
    document.body.append(dlg);
    dlg.showModal();
    (typed || (opts.danger ? cancel : go)).focus();
  }

  // ---------- job panel ----------

  const shown = new Map();      // id -> job view (jobs this page shows)
  const dismissed = new Set();
  const doneCbs = [];
  let timer = null;
  let panel = null;

  const active = (j) => j.state === 'queued' || j.state === 'preparing' || j.state === 'running';

  function ensurePanel() {
    if (!panel) {
      panel = el('div', { class: 'jobs-panel', 'aria-live': 'polite' });
      document.body.append(panel);
    }
    return panel;
  }

  function track(job) {
    shown.set(job.id, job);
    render();
    schedule(300);
  }

  function schedule(ms) {
    clearTimeout(timer);
    timer = setTimeout(poll, ms);
  }

  async function poll() {
    let jobs;
    try {
      const r = await fetch(abs('/api/jobs'), { headers: { Accept: 'application/json' } });
      jobs = await r.json();
    } catch { schedule(3000); return; }
    for (const j of jobs) {
      const prev = shown.get(j.id);
      if (prev || active(j)) {
        if (dismissed.has(j.id)) continue;
        shown.set(j.id, j);
        if (prev && active(prev) && !active(j)) doneCbs.forEach((cb) => { try { cb(j); } catch (e) { console.error(e); } });
      }
    }
    render();
    if ([...shown.values()].some(active)) schedule(700);
  }

  function summary(j) {
    if (j.kind === 'delete') {
      const t = j.results.reduce((a, r) => { a.deleted += r.tally.deleted; a.failed += r.tally.failed; a.bytes += r.tally.bytes; return a; }, { deleted: 0, failed: 0, bytes: 0 });
      const bits = [`${t.deleted} deleted for good${t.bytes ? ` (${fmtSize(t.bytes)})` : ''}`];
      if (t.failed) bits.push(`${t.failed} failed`);
      return { text: bits.join(' · '), failed: t.failed };
    }
    const t = j.results.reduce((a, r) => {
      a.restored += r.tally.restored; a.alongside += r.tally.alongside; a.already += r.tally.already;
      a.failed += r.tally.failed + (r.ok || r.tally.failed ? 0 : 1); a.bytes += r.tally.bytes;
      return a;
    }, { restored: 0, alongside: 0, already: 0, failed: 0, bytes: 0 });
    const bits = [`${t.restored} restored${t.bytes ? ` (${fmtSize(t.bytes)})` : ''}`];
    if (t.alongside) bits.push(`${t.alongside} placed alongside existing`);
    if (t.already) bits.push(`${t.already} already there`);
    if (t.failed) bits.push(`${t.failed} failed`);
    return { text: bits.join(' · '), failed: t.failed };
  }

  function card(j) {
    const n = `${j.items} item${j.items === 1 ? '' : 's'}`;
    const title = j.kind === 'delete' ? `Delete ${n} from the recycle bin`
      : `Restore ${n} ${j.kind === 'recycle' ? 'from the recycle bin' : 'from snapshot'}`;
    const close = el('button', { type: 'button', class: 'job-x', title: 'Dismiss', text: '×', onclick: () => { dismissed.add(j.id); shown.delete(j.id); render(); } });
    const kids = [el('div', { class: 'job-head' }, el('strong', { text: title }), active(j) ? null : close)];
    if (active(j)) {
      const pct = j.bytes_total ? Math.min(100, (100 * j.bytes_done) / j.bytes_total) : (j.files_total ? (100 * j.files_done) / j.files_total : 0);
      const label = j.state === 'queued' ? 'Waiting…' : j.state === 'preparing' ? 'Counting files…'
        : `${j.files_done} of ${j.files_total} files · ${fmtSize(j.bytes_done)} of ${fmtSize(j.bytes_total)}`;
      kids.push(
        el('div', { class: 'job-bar' }, el('div', { class: 'job-fill', style: `width:${pct.toFixed(1)}%` })),
        el('div', { class: 'job-line', text: label }),
        j.current ? el('div', { class: 'job-cur', text: j.current, title: j.current }) : null,
        el('button', {
          type: 'button', class: 'job-cancel', text: 'Cancel',
          onclick: async (ev) => {
            ev.target.disabled = true;
            await fetch(abs(`/api/jobs/${j.id}/cancel`), { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' });
            schedule(100);
          },
        }),
      );
    } else {
      const s = summary(j);
      const status = j.state === 'cancelled' ? `Cancelled · ${s.text}` : s.text;
      kids.push(el('div', { class: `job-line ${s.failed || j.state === 'cancelled' ? 'bad' : 'good'}`, text: `${s.failed ? '⚠' : '✓'} ${status}` }));
      const det = el('details', null, el('summary', { text: 'Details' }),
        el('ul', { class: 'job-results' }, j.results.map((r) => el('li', null,
          el('div', { class: 'jr-src', text: r.source }),
          r.target ? el('div', { class: 'jr-dst', text: `→ ${r.target}` }) : null,
          r.error ? el('div', { class: 'jr-err', text: r.error }) : null,
          r.tally.notes.map((n) => el('div', { class: 'jr-note', text: n }))))));
      kids.push(det);
    }
    return el('div', { class: `job-card ${j.state}` }, kids);
  }

  function render() {
    const p = ensurePanel();
    const jobs = [...shown.values()].sort((a, b) => b.id - a.id);
    p.replaceChildren(...jobs.map(card));
    p.hidden = jobs.length === 0;
  }

  window.Anamnesis = {
    confirmRestore,
    confirmDelete,
    onJobDone: (cb) => doneCbs.push(cb),
    fmtSize,
  };

  // Show restores already running (e.g. started in another tab) on page load.
  document.addEventListener('DOMContentLoaded', () => { ensurePanel().hidden = true; poll(); });
})();
