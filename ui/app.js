'use strict';

(() => {
  const T = window.__TAURI__;
  const api = T ? { invoke: T.core.invoke, listen: T.event.listen } : window.__OMF_MOCK__;
  if (!api) {
    document.body.innerHTML = '<p style="padding:24px">Tauri 런타임을 찾을 수 없습니다.</p>';
    return;
  }
  const { invoke, listen } = api;

  const isMac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
  const MOD = isMac ? 'metaKey' : 'ctrlKey';
  const cssRowH = () => parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--row-h')) || 26;
  let ROW_H = cssRowH();
  const PAGE = 200;
  const MAX_PX = 8000000; // browsers cap element height; beyond this the scrollbar is scaled
  const CONTENT_PAGE = 60;

  const $ = (s) => document.querySelector(s);
  const q = $('#q');
  const vlist = $('#vlist');
  const vspacer = $('#vspacer');
  const vrows = $('#vrows');
  const clist = $('#clist');
  const emptyEl = $('#empty');
  const thead = $('#thead');
  const filesView = $('#files-view');
  const contentView = $('#content-view');
  const menu = $('#menu');
  const toastEl = $('#toast');

  const st = {
    mode: localStorage.getItem('omf.mode') === 'content' ? 'content' : 'files',
    sort: localStorage.getItem('omf.sort') || 'name',
    desc: localStorage.getItem('omf.desc') === '1',
    seq: 0,
    status: null,
    f: { id: 0, total: 0, pages: new Map(), prevPages: null, loading: new Set(), sel: -1, re: null, ms: 0, version: -1, epoch: -1, searched: false },
    c: { query: '', total: 0, hits: [], sel: -1, ms: 0, loading: false, version: -1, error: '', searched: false, re: null },
  };

  // ---- helpers --------------------------------------------------------------------------------
  const ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ESC[c]);
  const nf = new Intl.NumberFormat('ko-KR');
  const num = (n) => nf.format(n || 0);
  const nfc = (s) => (s && s.normalize ? s.normalize('NFC') : s || '');
  const errMsg = (e) => (typeof e === 'string' ? e : (e && e.message) || String(e));
  const reEscape = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

  function fmtSize(b) {
    if (b < 1024) return `${b} B`;
    const u = ['KB', 'MB', 'GB', 'TB'];
    let v = b / 1024;
    let i = 0;
    while (v >= 1024 && i < u.length - 1) {
      v /= 1024;
      i++;
    }
    return `${v >= 100 ? Math.round(v) : v.toFixed(1)} ${u[i]}`;
  }

  function fmtDate(sec) {
    if (!sec) return '';
    const d = new Date(sec * 1000);
    const p = (n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
  }

  function buildRe(list) {
    const parts = (list || []).filter(Boolean).sort((a, b) => b.length - a.length).map(reEscape);
    if (!parts.length) return null;
    try {
      return new RegExp(parts.join('|'), 'gi');
    } catch {
      return null;
    }
  }

  function hl(text, re) {
    if (!re) return esc(text);
    let out = '';
    let last = 0;
    re.lastIndex = 0;
    let m;
    while ((m = re.exec(text))) {
      if (!m[0]) {
        re.lastIndex++;
        continue;
      }
      out += `${esc(text.slice(last, m.index))}<mark>${esc(m[0])}</mark>`;
      last = m.index + m[0].length;
    }
    return out + esc(text.slice(last));
  }

  /** Plain words of a content query (for highlighting file names). */
  function contentWords(query) {
    const out = [];
    const re = /(!?)"([^"]*)"|(\S+)/g;
    let m;
    while ((m = re.exec(query))) {
      const neg = m[1] || (m[3] && m[3].startsWith('!'));
      const w = (m[2] ?? m[3] ?? '').replace(/^!/, '').replace(/\*$/, '');
      if (!neg && w && !/^ext:/i.test(w)) out.push(w);
    }
    return out;
  }

  const CAT = {};
  const addCat = (cat, exts) => exts.split(' ').forEach((e) => (CAT[e] = cat));
  addCat('pdf', 'pdf');
  addCat('hwp', 'hwp hwpx hwt');
  addCat('doc', 'doc docx odt rtf pages');
  addCat('xls', 'xls xlsx xlsm csv tsv ods numbers');
  addCat('ppt', 'ppt pptx odp key');
  addCat('txt', 'txt md markdown log');
  addCat('img', 'jpg jpeg png gif bmp webp svg heic tif tiff psd ai ico raw');
  addCat('vid', 'mp4 mov avi mkv wmv webm m4v flv');
  addCat('aud', 'mp3 wav flac m4a aac ogg wma');
  addCat('zip', 'zip rar 7z tar gz bz2 xz dmg iso alz egg');
  addCat('exe', 'exe msi app bat cmd sh ps1 dll pkg');
  addCat('code', 'js mjs ts jsx tsx py rs java kt c h cpp hpp cs go rb php html htm css scss json xml yml yaml toml sql swift vue ipynb r');

  function icon(name, isDir) {
    if (isDir) {
      return '<svg class="ic ic-dir" viewBox="0 0 16 16"><path d="M1.5 4.3c0-.8.6-1.4 1.4-1.4h3.3l1.5 1.6h5.4c.8 0 1.4.6 1.4 1.4v6.6c0 .8-.6 1.4-1.4 1.4H2.9c-.8 0-1.4-.6-1.4-1.4z"/></svg>';
    }
    const dot = name.lastIndexOf('.');
    const ext = dot > 0 ? name.slice(dot + 1).toLowerCase() : '';
    const cat = CAT[ext] || 'gen';
    return `<svg class="ic ic-file c-${cat}" viewBox="0 0 16 16"><path class="pg" d="M3.5 1.5h5.7l3.3 3.3v9.7h-9z"/><path class="fold" d="M9.2 1.5v3.3h3.3"/><rect class="band" x="3.5" y="10" width="9" height="4.5"/></svg>`;
  }

  let toastTimer = 0;
  function toast(msg, err = false) {
    toastEl.textContent = msg;
    toastEl.className = `toast${err ? ' err' : ''}`;
    toastEl.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toastEl.hidden = true), err ? 4500 : 1800);
  }

  // ---- mode & search dispatch -----------------------------------------------------------------
  const PLACEHOLDER = {
    files: '파일·폴더 이름 검색      예) 보고서 ext:hwp;pdf   !임시   *.xlsx',
    content: '문서 본문 검색      예) 예산 집행   "연구 계획"   ext:hwp',
  };

  function setMode(mode, run = true) {
    st.mode = mode;
    localStorage.setItem('omf.mode', mode);
    document.querySelectorAll('.seg-btn').forEach((b) => b.classList.toggle('active', b.dataset.mode === mode));
    filesView.hidden = mode !== 'files';
    contentView.hidden = mode !== 'content';
    q.placeholder = PLACEHOLDER[mode];
    hideMenu();
    renderEmpty();
    renderResultStatus();
    if (run) runSearch();
    q.focus();
  }

  let searchTimer = 0;
  function scheduleSearch() {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => runSearch(), st.mode === 'files' ? 25 : 220);
  }

  function runSearch(keep = false) {
    return st.mode === 'files' ? searchFiles(keep) : searchContent(keep);
  }

  // Live changes re-run the current search, but only while the window is in front (re-sorting
  // millions of rows in the background would just burn CPU) and less often for huge results.
  let refreshTimer = 0;
  let lastRefresh = 0;
  let staleWhileHidden = false;
  function refreshSoon() {
    if (!document.hasFocus()) {
      staleWhileHidden = true;
      return;
    }
    if (refreshTimer) return;
    const every = st.mode === 'files' && st.f.total > 200000 ? 3000 : 1200;
    const wait = Math.max(0, every - (Date.now() - lastRefresh));
    refreshTimer = setTimeout(() => {
      refreshTimer = 0;
      lastRefresh = Date.now();
      runSearch(true);
    }, wait);
  }
  window.addEventListener('focus', () => {
    if (!staleWhileHidden) return;
    staleWhileHidden = false;
    refreshSoon();
  });

  // ---- file-name results (virtual list) -------------------------------------------------------
  let busyTimer = 0;
  function searching(on) {
    clearTimeout(busyTimer);
    if (on) busyTimer = setTimeout(() => ($('#st-result').textContent = '검색 중…'), 150);
  }

  async function searchFiles(keep) {
    const seq = ++st.seq;
    let r;
    if (!keep) searching(true);
    try {
      r = await invoke('search_files', { query: q.value, sort: st.sort, desc: st.desc });
    } catch (e) {
      if (seq === st.seq) {
        searching(false);
        toast(errMsg(e), true);
      }
      return;
    }
    if (seq === st.seq) searching(false);
    if (seq !== st.seq || st.mode !== 'files') return;
    const f = st.f;
    f.prevPages = keep ? f.pages : null;
    f.id = r.id;
    f.total = r.total;
    f.pages = new Map();
    f.loading = new Set();
    f.re = buildRe(r.highlight);
    f.ms = r.elapsed_ms;
    f.version = r.version;
    f.epoch = r.epoch;
    f.searched = true;
    if (keep) {
      f.sel = Math.min(f.sel, r.total - 1);
    } else {
      vlist.scrollTop = 0;
      f.sel = r.total ? 0 : -1;
    }
    renderFiles();
    renderEmpty();
    renderResultStatus();
  }

  function viewport() {
    const h = vlist.clientHeight;
    const total = st.f.total;
    const contentH = total * ROW_H;
    const spacerH = Math.min(contentH, MAX_PX);
    const scaled = contentH > MAX_PX;
    const visRows = h / ROW_H;
    let first = vlist.scrollTop / ROW_H;
    if (scaled) {
      const maxScroll = Math.max(1, spacerH - h);
      first = (vlist.scrollTop / maxScroll) * Math.max(0, total - visRows);
    }
    return { h, total, spacerH, scaled, visRows, first };
  }

  function scrollForFirst(row) {
    const v = viewport();
    if (!v.scaled) return row * ROW_H;
    const maxScroll = Math.max(1, v.spacerH - v.h);
    return (row / Math.max(1, v.total - v.visRows)) * maxScroll;
  }

  function getRow(i) {
    const p = Math.floor(i / PAGE);
    const page = st.f.pages.get(p);
    if (!page) {
      loadPage(p);
      const old = st.f.prevPages && st.f.prevPages.get(p);
      return old ? old[i - p * PAGE] || null : null;
    }
    return page[i - p * PAGE] || null;
  }

  function loadPage(p) {
    const f = st.f;
    if (f.loading.has(p) || p * PAGE >= f.total) return;
    f.loading.add(p);
    const id = f.id;
    invoke('get_rows', { id, offset: p * PAGE, limit: PAGE })
      .then((r) => {
        if (id !== f.id) return;
        f.loading.delete(p);
        if (r.stale) {
          refreshSoon();
          return;
        }
        f.pages.set(p, r.rows);
        if (f.pages.size > 60) {
          const cur = Math.floor(viewport().first / PAGE);
          const far = [...f.pages.keys()].sort((a, b) => Math.abs(b - cur) - Math.abs(a - cur));
          far.slice(0, f.pages.size - 40).forEach((k) => f.pages.delete(k));
        }
        scheduleRender();
      })
      .catch((e) => {
        f.loading.delete(p);
        toast(errMsg(e), true);
      });
  }

  let rafPending = false;
  function scheduleRender() {
    if (rafPending) return;
    rafPending = true;
    requestAnimationFrame(() => {
      rafPending = false;
      renderFiles();
    });
  }

  function rowHtml(r, i) {
    const cls = `row${i % 2 ? ' odd' : ''}${i === st.f.sel ? ' sel' : ''}`;
    if (!r) return `<div class="${cls} ph" data-i="${i}"></div>`;
    const name = nfc(r.name);
    return (
      `<div class="${cls}" data-i="${i}">` +
      `<div class="c name" title="${esc(name)}">${icon(name, r.is_dir)}<span class="nm">${hl(name, st.f.re)}</span></div>` +
      `<div class="c path" title="${esc(r.dir)}">${esc(r.dir)}</div>` +
      `<div class="c size">${r.is_dir ? '' : fmtSize(r.size)}</div>` +
      `<div class="c mtime">${fmtDate(r.mtime)}</div></div>`
    );
  }

  function renderFiles() {
    const v = viewport();
    vspacer.style.height = `${v.spacerH}px`;
    const first = Math.max(0, Math.floor(v.first));
    const offset = (v.first - first) * ROW_H;
    const end = Math.min(v.total, first + Math.ceil(v.h / ROW_H) + 2);
    vrows.style.transform = `translateY(${Math.max(0, vlist.scrollTop - offset)}px)`;
    let html = '';
    for (let i = first; i < end; i++) html += rowHtml(getRow(i), i);
    vrows.innerHTML = html;
    if (end < v.total) getRow(Math.min(v.total - 1, end + PAGE / 2));
    thead.style.paddingRight = `${12 + vlist.offsetWidth - vlist.clientWidth}px`;
  }

  function ensureVisible(i) {
    const v = viewport();
    if (!v.scaled) {
      const top = i * ROW_H;
      if (top < vlist.scrollTop) vlist.scrollTop = top;
      else if (top + ROW_H > vlist.scrollTop + v.h) vlist.scrollTop = top + ROW_H - v.h;
      return;
    }
    const full = Math.max(1, Math.floor(v.h / ROW_H));
    if (i < v.first) vlist.scrollTop = scrollForFirst(i);
    else if (i > v.first + full - 1) vlist.scrollTop = scrollForFirst(i - full + 1);
  }

  function selectFile(i, ensure = true) {
    const f = st.f;
    if (!f.total) return;
    f.sel = Math.max(0, Math.min(f.total - 1, i));
    if (ensure) ensureVisible(f.sel);
    vrows.querySelectorAll('.row.sel').forEach((el) => el.classList.remove('sel'));
    const el = vrows.querySelector(`.row[data-i="${f.sel}"]`);
    if (el) el.classList.add('sel');
  }

  function renderSortHeader() {
    thead.querySelectorAll('.th').forEach((th) => {
      const on = th.dataset.sort === st.sort;
      th.classList.toggle('sorted', on);
      th.classList.toggle('desc', on && st.desc);
    });
  }

  // ---- content results ------------------------------------------------------------------------
  async function searchContent(keep) {
    const seq = ++st.seq;
    const query = q.value.trim();
    const c = st.c;
    if (!query) {
      Object.assign(c, { query: '', total: 0, hits: [], sel: -1, error: '', searched: false, loading: false });
      renderContent();
      renderEmpty();
      renderResultStatus();
      return;
    }
    let r;
    try {
      r = await invoke('search_content', { query, offset: 0, limit: CONTENT_PAGE });
    } catch (e) {
      if (seq !== st.seq) return;
      Object.assign(c, { query, total: 0, hits: [], sel: -1, error: errMsg(e), searched: true, loading: false });
      renderContent();
      renderEmpty();
      renderResultStatus();
      return;
    }
    if (seq !== st.seq || st.mode !== 'content') return;
    const prevSel = c.sel;
    Object.assign(c, {
      query,
      total: r.total,
      hits: r.hits,
      ms: r.elapsed_ms,
      version: r.version,
      error: '',
      searched: true,
      loading: false,
      re: buildRe(contentWords(query)),
    });
    c.sel = keep ? Math.min(prevSel, r.hits.length - 1) : r.hits.length ? 0 : -1;
    if (!keep) clist.scrollTop = 0;
    renderContent();
    renderEmpty();
    renderResultStatus();
  }

  async function loadMoreContent() {
    const c = st.c;
    if (c.loading || !c.query || c.hits.length >= c.total) return;
    c.loading = true;
    const query = c.query;
    const more = $('#more');
    if (more) more.textContent = '불러오는 중…';
    try {
      const r = await invoke('search_content', { query, offset: c.hits.length, limit: CONTENT_PAGE });
      if (query !== c.query) return;
      c.hits = c.hits.concat(r.hits);
      c.total = r.total;
    } catch (e) {
      toast(errMsg(e), true);
    } finally {
      c.loading = false;
    }
    renderContent();
  }

  function hitHtml(h, i) {
    const name = nfc(h.name);
    const snip = h.snippet.map((s) => (s.h ? `<mark>${esc(nfc(s.t))}</mark>` : esc(nfc(s.t)))).join('');
    return (
      `<div class="hit${i === st.c.sel ? ' sel' : ''}" data-i="${i}">` +
      `<div class="hit-head">${icon(name, false)}<span class="hit-name" title="${esc(h.path)}">${hl(name, st.c.re)}</span>` +
      `<span class="hit-meta">${fmtSize(h.size)} · ${fmtDate(h.mtime)}</span></div>` +
      `<div class="hit-path" title="${esc(h.dir)}">${esc(h.dir)}</div>` +
      (snip ? `<div class="hit-snip">${snip}</div>` : '') +
      '</div>'
    );
  }

  function renderContent() {
    const c = st.c;
    let html = c.hits.map(hitHtml).join('');
    if (c.hits.length < c.total) {
      html += `<div class="more" id="more">${num(c.hits.length)} / ${num(c.total)} · 스크롤하면 더 불러옵니다</div>`;
    }
    clist.innerHTML = html;
  }

  function selectHit(i, ensure = true) {
    const c = st.c;
    if (!c.hits.length) return;
    clist.querySelectorAll('.hit.sel').forEach((el) => el.classList.remove('sel'));
    c.sel = Math.max(0, Math.min(c.hits.length - 1, i));
    const el = clist.querySelector(`.hit[data-i="${c.sel}"]`);
    if (el) {
      el.classList.add('sel');
      if (ensure) el.scrollIntoView({ block: 'nearest' });
    }
    if (c.sel >= c.hits.length - 4) loadMoreContent();
  }

  // ---- empty states & status bar ----------------------------------------------------------------
  function contentProgressHtml(s) {
    if (s.content_error) return `<div>${esc(s.content_error)}</div>`;
    if (!s.content_enabled) return '<div>본문 색인이 꺼져 있습니다. 설정에서 켤 수 있습니다.</div>';
    if (!s.content_indexing) return `<div>문서 ${num(s.content_docs)}개 색인됨</div>`;
    if (s.content_phase === 'scan' || !s.content_total) {
      return '<div>색인할 문서를 찾는 중…</div><div class="bar indet"><i></i></div>';
    }
    const pct = Math.min(100, (s.content_done / Math.max(1, s.content_total)) * 100);
    return `<div>본문 색인 중 ${num(s.content_done)} / ${num(s.content_total)}</div><div class="bar"><i style="width:${pct.toFixed(1)}%"></i></div>`;
  }

  function renderEmpty() {
    const s = st.status;
    let html = '';
    if (st.mode === 'files') {
      const f = st.f;
      if (f.searched && f.total === 0) {
        if (s && s.scanning && s.files + s.dirs === 0) {
          html =
            `<div class="big">파일 목록을 만드는 중입니다</div><div>${num(s.scanned)}개 확인</div>` +
            '<div class="bar indet"><i></i></div><div>처음 한 번만 오래 걸리고, 이후에는 바로 열립니다.</div>';
        } else if (q.value.trim()) {
          html = `<div class="big">일치하는 항목이 없습니다</div><div><code>${esc(q.value.trim())}</code></div>`;
        } else if (s && !s.scanning) {
          html = '<div class="big">색인된 파일이 없습니다</div><div>설정에서 색인할 폴더를 확인하세요.</div>';
        }
      }
    } else {
      const c = st.c;
      if (!c.query) {
        html =
          '<div class="big">문서 내용으로 검색합니다</div><div>HWP · PDF · Word · Excel · PowerPoint · 텍스트 · 코드</div>' +
          (s ? contentProgressHtml(s) : '');
      } else if (c.error) {
        html = `<div class="big">본문 검색을 할 수 없습니다</div><div>${esc(c.error)}</div>`;
      } else if (c.searched && c.total === 0) {
        html =
          `<div class="big">일치하는 문서가 없습니다</div><div><code>${esc(c.query)}</code></div>` +
          (s && s.content_indexing ? contentProgressHtml(s) : '');
      }
    }
    emptyEl.innerHTML = html;
    emptyEl.hidden = !html;
  }

  function renderStatus() {
    const s = st.status;
    if (!s) return;
    const sf = $('#st-files');
    const sc = $('#st-content');
    sf.innerHTML = s.scanning
      ? `<i class="dot busy"></i>파일 스캔 중 ${num(s.scanned)}${s.files + s.dirs ? ` · 현재 ${num(s.files + s.dirs)}` : ''}`
      : `<i class="dot ok"></i>파일 ${num(s.files)} · 폴더 ${num(s.dirs)}`;
    let html;
    if (s.content_error) html = '<i class="dot err"></i>본문 색인 오류';
    else if (!s.content_enabled) html = '<i class="dot"></i>본문 색인 꺼짐';
    else if (s.content_indexing) {
      html =
        s.content_phase === 'scan' || !s.content_total
          ? '<i class="dot busy"></i>본문 문서 확인 중'
          : `<i class="dot busy"></i>본문 색인 ${num(s.content_done)} / ${num(s.content_total)}`;
    } else html = `<i class="dot ok"></i>본문 문서 ${num(s.content_docs)}`;
    sc.innerHTML = html;
    sc.title = s.content_error || '';
  }

  function renderResultStatus() {
    const el = $('#st-result');
    const ms = (v) => `${v.toFixed(v < 10 ? 1 : 0)} ms`;
    if (st.mode === 'files') {
      const f = st.f;
      el.textContent = f.searched ? `${num(f.total)}개 · ${ms(f.ms)}` : '';
    } else {
      const c = st.c;
      el.textContent = c.query && !c.error ? `${num(c.total)}개 문서 · ${ms(c.ms)}` : '';
    }
  }

  function onStatus(s) {
    st.status = s;
    renderStatus();
    if (st.mode === 'files') {
      if (st.f.searched && (s.epoch !== st.f.epoch || s.files_version !== st.f.version)) refreshSoon();
    } else if (st.c.query && s.content_version !== st.c.version && clist.scrollTop < 40 && !st.c.loading) {
      refreshSoon();
    }
    renderEmpty();
  }

  // ---- actions --------------------------------------------------------------------------------
  function currentItem() {
    if (st.mode === 'files') {
      const r = st.f.sel >= 0 ? getRow(st.f.sel) : null;
      return r ? { path: r.path, name: r.name, dir: r.dir } : null;
    }
    const h = st.c.hits[st.c.sel];
    return h ? { path: h.path, name: h.name, dir: h.dir } : null;
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
      return;
    } catch {
      /* fall back below */
    }
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    document.execCommand('copy');
    ta.remove();
    q.focus();
  }

  async function act(kind) {
    const item = currentItem();
    if (!item) return;
    try {
      if (kind === 'open') await invoke('open_path', { path: item.path });
      else if (kind === 'reveal') await invoke('reveal_path', { path: item.path });
      else if (kind === 'copy-path') {
        await copyText(item.path);
        toast('전체 경로를 복사했습니다');
      } else if (kind === 'copy-name') {
        await copyText(item.name);
        toast('이름을 복사했습니다');
      } else if (kind === 'copy-dir') {
        await copyText(item.dir);
        toast('폴더 경로를 복사했습니다');
      }
    } catch (e) {
      toast(errMsg(e), true);
    }
  }

  function showMenu(x, y) {
    menu.hidden = false;
    const r = menu.getBoundingClientRect();
    menu.style.left = `${Math.max(4, Math.min(x, innerWidth - r.width - 6))}px`;
    menu.style.top = `${Math.max(4, Math.min(y, innerHeight - r.height - 6))}px`;
  }
  function hideMenu() {
    menu.hidden = true;
  }

  // Double-click detection that survives re-rendering of the row elements.
  let lastDown = { t: 0, i: -1, mode: '' };
  function isDouble(i) {
    const now = Date.now();
    const dbl = lastDown.i === i && lastDown.mode === st.mode && now - lastDown.t < 450;
    lastDown = dbl ? { t: 0, i: -1, mode: '' } : { t: now, i, mode: st.mode };
    return dbl;
  }

  function move(d) {
    if (st.mode === 'files') {
      const f = st.f;
      if (!f.total) return;
      selectFile(d === Infinity ? f.total - 1 : d === -Infinity ? 0 : Math.max(0, f.sel) + (f.sel < 0 ? 0 : d));
    } else {
      const c = st.c;
      if (!c.hits.length) return;
      selectHit(d === Infinity ? c.hits.length - 1 : d === -Infinity ? 0 : Math.max(0, c.sel) + (c.sel < 0 ? 0 : d));
    }
  }

  function pageSize() {
    return st.mode === 'files' ? Math.max(1, Math.floor(vlist.clientHeight / ROW_H) - 1) : 5;
  }

  // ---- settings & help ------------------------------------------------------------------------
  const dlgSettings = $('#settings');
  const dlgHelp = $('#help');
  const form = $('#settings-form');
  const lines = (s) => s.split(/\r?\n/).map((x) => x.trim()).filter(Boolean);

  function fillForm(s) {
    form.elements.file_roots.value = s.file_roots.join('\n');
    form.elements.exclude.value = s.exclude.join('\n');
    form.elements.content_roots.value = s.content_roots.join('\n');
    form.elements.content_exclude.value = s.content_exclude.join('\n');
    form.elements.content_extensions.value = s.content_extensions.join(', ');
    form.elements.max_content_file_mb.value = s.max_content_file_mb;
    form.elements.content_enabled.checked = s.content_enabled;
    form.elements.rescan_on_startup.checked = s.rescan_on_startup;
    form.elements.watch_changes.checked = s.watch_changes;
  }

  function readForm() {
    const el = form.elements;
    return {
      file_roots: lines(el.file_roots.value),
      exclude: lines(el.exclude.value),
      content_enabled: el.content_enabled.checked,
      content_roots: lines(el.content_roots.value),
      content_exclude: lines(el.content_exclude.value),
      content_extensions: el.content_extensions.value.split(/[\s,;]+/).map((x) => x.trim()).filter(Boolean),
      max_content_file_mb: Math.max(1, parseInt(el.max_content_file_mb.value, 10) || 50),
      rescan_on_startup: el.rescan_on_startup.checked,
      watch_changes: el.watch_changes.checked,
    };
  }

  // ---- appearance (font / size / theme) -------------------------------------------------------
  const UI = window.__omfUi;
  const FALLBACK_FONTS = ['Pretendard', 'Malgun Gothic', 'NanumGothic', 'NanumBarunGothic', 'NanumSquare', 'Noto Sans KR',
    'Spoqa Han Sans Neo', 'IBM Plex Sans KR', 'SUIT', 'Wanted Sans', 'Apple SD Gothic Neo', 'Gulim', 'Dotum', 'Segoe UI', 'D2Coding'];
  let fontsReady = null;
  let uiSaved = false;

  function addOpt(parent, value, label) {
    const o = document.createElement('option');
    o.value = value;
    o.textContent = label;
    parent.appendChild(o);
    return o;
  }

  function loadFonts() {
    if (fontsReady) return fontsReady;
    const sel = form.elements.ui_font;
    fontsReady = invoke('list_fonts')
      .catch(() => FALLBACK_FONTS.map((name) => ({ name, label: name, hangul: true })))
      .then((list) => {
        const groups = [
          ['한글 글꼴', list.filter((f) => f.hangul)],
          ['기타 글꼴', list.filter((f) => !f.hangul)],
        ];
        for (const [title, items] of groups) {
          if (!items.length) continue;
          const g = document.createElement('optgroup');
          g.label = title;
          items.forEach((f) => addOpt(g, f.name, f.label !== f.name ? `${f.label}  (${f.name})` : f.name));
          sel.appendChild(g);
        }
      });
    return fontsReady;
  }

  function fillUi(v) {
    const el = form.elements;
    if (!el.ui_size.options.length) UI.SIZES.forEach((n) => addOpt(el.ui_size, n, n === UI.DEF.size ? `${n}px (기본)` : `${n}px`));
    if (v.font && ![...el.ui_font.options].some((o) => o.value === v.font)) addOpt(el.ui_font, v.font, `${v.font} (설치 안 됨)`);
    el.ui_font.value = v.font;
    if (![...el.ui_size.options].some((o) => Number(o.value) === v.size)) addOpt(el.ui_size, v.size, `${v.size}px`);
    el.ui_size.value = String(v.size);
    el.ui_theme.value = v.theme;
    updatePreview(v);
  }

  function readUi() {
    const el = form.elements;
    return { font: el.ui_font.value, size: Number(el.ui_size.value), theme: el.ui_theme.value };
  }

  function updatePreview(v) {
    const pv = $('#font-preview');
    pv.style.fontFamily = v.font ? `"${v.font}", var(--font-base)` : '';
    pv.querySelector('small').textContent = v.font || 'Pretendard (기본)';
  }

  ['ui_font', 'ui_size', 'ui_theme'].forEach((n) =>
    form.elements[n].addEventListener('change', () => {
      const v = readUi();
      updatePreview(v);
      UI.preview(v);
    }),
  );

  window.addEventListener('omf-ui', () => {
    const h = cssRowH();
    if (h === ROW_H) return;
    const sel = st.f.sel;
    ROW_H = h;
    renderFiles();
    if (sel >= 0) ensureVisible(sel);
  });

  async function openSettings() {
    hideMenu();
    try {
      fillForm(await invoke('get_settings'));
      await loadFonts();
    } catch (e) {
      toast(errMsg(e), true);
      return;
    }
    uiSaved = false;
    fillUi(UI.saved());
    dlgSettings.showModal();
  }

  function openHelp() {
    hideMenu();
    dlgHelp.showModal();
  }

  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    try {
      UI.save(readUi());
      uiSaved = true;
      await invoke('save_settings', { settings: readForm() });
      dlgSettings.close();
      toast('설정을 저장했습니다');
    } catch (err) {
      toast(errMsg(err), true);
    }
  });

  $('#btn-rescan').addEventListener('click', async () => {
    try {
      await invoke('rescan_files');
      toast('파일명 스캔을 시작했습니다');
    } catch (e) {
      toast(errMsg(e), true);
    }
  });

  let rebuildArmed = 0;
  $('#btn-rebuild').addEventListener('click', async (e) => {
    const btn = e.currentTarget;
    if (!rebuildArmed) {
      btn.textContent = '한 번 더 누르면 재색인';
      rebuildArmed = setTimeout(() => {
        rebuildArmed = 0;
        btn.textContent = '본문 전체 재색인';
      }, 3000);
      return;
    }
    clearTimeout(rebuildArmed);
    rebuildArmed = 0;
    btn.textContent = '본문 전체 재색인';
    try {
      await invoke('rebuild_content');
      toast('본문 재색인을 시작했습니다');
    } catch (err) {
      toast(errMsg(err), true);
    }
  });

  $('#btn-defaults').addEventListener('click', async () => {
    try {
      fillUi(UI.DEF);
      UI.preview(UI.DEF);
      fillForm(await invoke('default_settings'));
    } catch (e) {
      toast(errMsg(e), true);
    }
  });

  document.querySelectorAll('[data-close]').forEach((b) => b.addEventListener('click', () => b.closest('dialog').close()));
  [dlgSettings, dlgHelp].forEach((d) => d.addEventListener('close', () => q.focus()));
  dlgSettings.addEventListener('close', () => {
    if (!uiSaved) UI.revert();
  });

  // ---- updates --------------------------------------------------------------------------------
  const dlgUpdate = $('#update');
  const updBtn = $('#st-update');
  let updInfo = null;
  let updating = false;

  async function checkUpdate(manual) {
    if (updating) return;
    try {
      updInfo = await invoke('check_update');
    } catch (e) {
      if (manual) toast(errMsg(e), true);
      return;
    }
    updBtn.hidden = !updInfo;
    if (updInfo) {
      updBtn.textContent = `새 버전 ${updInfo.version}`;
      updBtn.title = '눌러서 업데이트';
      if (manual) openUpdate();
    } else if (manual) {
      toast('최신 버전입니다');
    }
  }

  function openUpdate() {
    if (!updInfo) return;
    hideMenu();
    $('#upd-ver').textContent = `v${updInfo.current}  →  v${updInfo.version}`;
    $('#upd-notes').textContent = (updInfo.notes || '').trim();
    $('#upd-msg').textContent = '내려받은 뒤 앱을 닫고 설치한 다음 다시 시작합니다.';
    dlgUpdate.querySelector('.upd-bar').hidden = true;
    $('#upd-go').disabled = false;
    if (!dlgUpdate.open) dlgUpdate.showModal();
  }

  $('#upd-go').addEventListener('click', async () => {
    if (updating || !updInfo) return;
    updating = true;
    $('#upd-go').disabled = true;
    dlgUpdate.querySelector('.upd-bar').hidden = false;
    $('#upd-msg').textContent = '내려받는 중…';
    try {
      const installed = await invoke('install_update');
      $('#upd-msg').textContent = installed
        ? '설치를 시작했습니다. 잠시 후 새 버전으로 다시 열립니다.'
        : '내려받기와 서명 확인을 마쳤습니다 (시험 모드라 설치는 하지 않았습니다).';
    } catch (e) {
      $('#upd-msg').textContent = errMsg(e);
      $('#upd-go').disabled = false;
      updating = false;
      checkUpdate(false); // the pending update was consumed; fetch it again so a retry works
      return;
    }
    updating = false;
  });

  listen('update-progress', (ev) => {
    const { done, total } = ev.payload;
    const bar = dlgUpdate.querySelector('.upd-bar i');
    if (total) {
      bar.style.width = `${Math.min(100, (done / total) * 100).toFixed(1)}%`;
      $('#upd-msg').textContent = `내려받는 중… ${fmtSize(done)} / ${fmtSize(total)}`;
    } else {
      $('#upd-msg').textContent = `내려받는 중… ${fmtSize(done)}`;
    }
  });

  updBtn.addEventListener('click', openUpdate);
  $('#btn-update').addEventListener('click', () => checkUpdate(true));
  dlgUpdate.addEventListener('close', () => q.focus());

  // ---- events ---------------------------------------------------------------------------------
  function onInput() {
    $('#clear').hidden = !q.value;
    scheduleSearch();
  }
  q.addEventListener('input', onInput);
  $('#clear').addEventListener('click', () => {
    q.value = '';
    onInput();
    q.focus();
  });

  document.querySelectorAll('.seg-btn').forEach((b) => b.addEventListener('click', () => setMode(b.dataset.mode)));
  $('#settings-btn').addEventListener('click', openSettings);
  $('#help-btn').addEventListener('click', openHelp);

  thead.addEventListener('click', (e) => {
    const th = e.target.closest('.th');
    if (!th) return;
    const key = th.dataset.sort;
    if (st.sort === key) st.desc = !st.desc;
    else {
      st.sort = key;
      st.desc = key === 'size' || key === 'mtime';
    }
    localStorage.setItem('omf.sort', st.sort);
    localStorage.setItem('omf.desc', st.desc ? '1' : '0');
    renderSortHeader();
    searchFiles(false);
  });

  vlist.addEventListener('scroll', () => {
    hideMenu();
    scheduleRender();
  });
  vrows.addEventListener('mousedown', (e) => {
    const row = e.target.closest('.row');
    if (!row) return;
    const i = Number(row.dataset.i);
    selectFile(i, false);
    if (e.button === 0 && isDouble(i)) act('open');
  });
  vrows.addEventListener('contextmenu', (e) => {
    const row = e.target.closest('.row');
    if (!row) return;
    e.preventDefault();
    selectFile(Number(row.dataset.i), false);
    showMenu(e.clientX, e.clientY);
  });

  clist.addEventListener('scroll', () => {
    hideMenu();
    if (clist.scrollTop + clist.clientHeight > clist.scrollHeight - 300) loadMoreContent();
  });
  clist.addEventListener('mousedown', (e) => {
    const hit = e.target.closest('.hit');
    if (!hit) return;
    const i = Number(hit.dataset.i);
    selectHit(i, false);
    if (e.button === 0 && isDouble(i)) act('open');
  });
  clist.addEventListener('contextmenu', (e) => {
    const hit = e.target.closest('.hit');
    if (!hit) return;
    e.preventDefault();
    selectHit(Number(hit.dataset.i), false);
    showMenu(e.clientX, e.clientY);
  });

  menu.addEventListener('click', (e) => {
    const b = e.target.closest('button[data-act]');
    if (!b) return;
    hideMenu();
    act(b.dataset.act);
    q.focus();
  });
  document.addEventListener('mousedown', (e) => {
    if (!menu.hidden && !menu.contains(e.target)) hideMenu();
  });
  window.addEventListener('blur', hideMenu);
  document.addEventListener('contextmenu', (e) => {
    if (!e.target.closest('input, textarea, .hit-snip')) e.preventDefault();
  });

  document.addEventListener('keydown', (e) => {
    if (document.querySelector('dialog[open]')) return;
    if (e.isComposing || e.keyCode === 229) return; // IME composition (한글 입력 중)
    const mod = e[MOD];
    if (mod && !e.shiftKey && (e.key === '1' || e.key === '2')) {
      e.preventDefault();
      setMode(e.key === '1' ? 'files' : 'content');
      return;
    }
    if (mod && ['f', 'l', 'k'].includes(e.key.toLowerCase())) {
      e.preventDefault();
      q.focus();
      q.select();
      return;
    }
    if (mod && e.key === ',') {
      e.preventDefault();
      openSettings();
      return;
    }
    if (mod && e.key.toLowerCase() === 'r') {
      e.preventDefault();
      runSearch(true);
      return;
    }
    if (e.key === 'F1') {
      e.preventDefault();
      openHelp();
      return;
    }
    if (e.key === 'F5') {
      e.preventDefault();
      runSearch(true);
      return;
    }
    if (e.key === 'Escape') {
      if (!menu.hidden) return hideMenu();
      if (q.value) {
        q.value = '';
        onInput();
      }
      q.focus();
      return;
    }
    if (mod && e.shiftKey && e.code === 'KeyC') {
      e.preventDefault();
      act('copy-path');
      return;
    }
    if (e.key === 'Enter') {
      e.preventDefault();
      act(mod ? 'reveal' : 'open');
      return;
    }
    let d = 0;
    if (e.key === 'ArrowDown') d = 1;
    else if (e.key === 'ArrowUp') d = -1;
    else if (e.key === 'PageDown') d = pageSize();
    else if (e.key === 'PageUp') d = -pageSize();
    else if (mod && e.key === 'Home') d = -Infinity;
    else if (mod && e.key === 'End') d = Infinity;
    if (d) {
      e.preventDefault();
      move(d);
    }
  });

  // ---- init -----------------------------------------------------------------------------------
  menu.querySelector('.reveal-label').textContent = isMac ? 'Finder에서 보기' : '탐색기에서 보기';
  if (isMac) {
    menu.querySelector('.k-reveal').textContent = '⌘ Enter';
    menu.querySelector('.k-copy').textContent = '⌘ ⇧ C';
    document.querySelectorAll('.help kbd').forEach((k) => {
      if (k.textContent === 'Ctrl') k.textContent = '⌘';
    });
    document.querySelectorAll('.seg-btn').forEach((b) => (b.title = b.title.replace('Ctrl', '⌘')));
  }
  renderSortHeader();
  setMode(st.mode, false);
  new ResizeObserver(() => scheduleRender()).observe(vlist);
  listen('status', (ev) => onStatus(ev.payload));
  invoke('get_status')
    .then(onStatus)
    .catch(() => {});
  runSearch();
  setTimeout(() => loadFonts().catch(() => {}), 4000); // warm the font list for the settings dialog
  invoke('app_version')
    .then((v) => ($('#app-ver').textContent = `v${v}`))
    .catch(() => {});
  setTimeout(() => checkUpdate(false), 8000);
  setInterval(() => checkUpdate(false), 6 * 3600 * 1000);
})();
