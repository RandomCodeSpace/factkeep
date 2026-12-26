'use strict';
const $ = s => document.querySelector(s), $$ = s => document.querySelectorAll(s);
const E = t => String(t).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
const count = (n, one, more = one + 's') => `${n.toLocaleString('en')} ${n == 1 ? one : more}`;

/* Movement. One clock moves everything at the rate of the screen, and it stops when nothing moves.
   Fallbacks for a slow computer: 30 steps each second (rate 1), then no movement and shadows without blur (rate 2). */
const STEP = 1000 / 30, live = new Map(), calm = matchMedia('(prefers-reduced-motion: reduce)');
let rate = 0, moving = false, timer = 0, last = 0, steps = 0, late = 0;
const frame = () => requestAnimationFrame(tick);

function tick() {
  const now = performance.now();
  steps++;
  if (now - last > (rate ? 2 * STEP : 25)) late++;
  last = now;
  for (const [key, a] of live) {
    const part = Math.min(1, (now - a.start) / a.ms);
    a.draw(1 - (1 - part) ** 3);
    if (part == 1 && live.get(key) == a) { live.delete(key); a.done?.(); }
  }
  if (live.size) { if (!rate) frame(); return; }
  clearInterval(timer);
  moving = false;
  if (steps < 20) return;
  if (late / steps > 1 / 3) slower(rate + 1);
  steps = late = 0;
}

/* A fallback stays on until the tab is closed. */
function slower(to) {
  rate = to;
  document.documentElement.classList.toggle('simple', rate > 1);
  try { sessionStorage.rate = rate; } catch { /* The fallback also works without storage. */ }
}
try { slower(+sessionStorage.rate || 0); } catch { /* as above */ }

function go(key, ms, draw, done) {
  if (calm.matches || rate > 1 || !ms) { live.delete(key); draw(1); done?.(); return; }
  const now = performance.now();
  live.set(key, { start: now - (rate && STEP), ms, draw, done });
  if (moving) return;
  moving = true;
  last = now;
  if (rate) timer = setInterval(frame, STEP);
  frame();
}

/* Moves a CSS variable of one element. */
function vary(el, name, to, ms) {
  if (!el) return;
  const now = (el.vary ??= {})[name] ??= { value: 0, to: 0 }, from = now.value;
  if (now.to == to) return;
  now.to = to;
  go(now, ms, e => { now.value = from + (to - from) * e; el.style.setProperty(name, now.value.toFixed(2)); });
}

/* Moves the selected key to a different place. */
const boxes = {};
function slide(el, key, to, ms) {
  const from = boxes[key], put = b => {
    el.style.transform = `translate(${b.x.toFixed(1)}px,${b.y.toFixed(1)}px)`;
    el.style.width = b.w.toFixed(1) + 'px';
    el.style.height = b.h.toFixed(1) + 'px';
    el.style.opacity = to ? 1 : 0;
  };
  if (!from || !to) { live.delete(key); boxes[key] = to; put(to || { x: 0, y: 0, w: 0, h: 0 }); return; }
  go(key, ms, e => {
    const b = {};
    for (const i of 'xywh') b[i] = from[i] + (to[i] - from[i]) * e;
    put(boxes[key] = b);
  });
}
const place = el => el && { x: el.offsetLeft, y: el.offsetTop, w: el.offsetWidth, h: el.offsetHeight };

/* Replaces a text, and moves the old one out. */
function swap(el, html, way) {
  const old = el.firstElementChild;
  if (old?.source == html) return;
  const fresh = document.createElement('div');
  fresh.innerHTML = html;
  fresh.source = html;
  el.querySelectorAll('.gone').forEach(x => x.remove());
  el.prepend(fresh);
  if (!old) return;
  old.className = 'gone';
  go(el, 230, e => {
    fresh.style.transform = `translateY(${((1 - e) * way).toFixed(1)}px)`;
    fresh.style.opacity = e.toFixed(2);
    old.style.transform = `translateY(${(-e * way).toFixed(1)}px)`;
    old.style.opacity = (1 - e).toFixed(2);
  }, () => old.remove());
}
const appear = el => go(el, 170, e => { el.style.opacity = e.toFixed(2); });

/* Data */
const minutes = -new Date().getTimezoneOffset();
async function get(name, ask = {}) {
  const answer = await fetch(`data/${name}?${new URLSearchParams({ minutes, ...ask })}`);
  if (!answer.ok) throw new Error(await answer.text());
  return answer.json();
}
let facts = [], days = [], calls = [], stamp = 0;

/* What the page shows */
let view = 'facts', topic = '', day = '', callDay = '', open = 0, month = '', words = '', oldest = false, project = '';
try { project = localStorage.project || ''; } catch { /* The page then starts with all projects. */ }

const short = name => name.slice(name.indexOf('/') + 1);
const harness = { claude: 'Claude Code', codex: 'Codex', opencode: 'OpenCode', antigravity: 'Antigravity' };
const RETIRED = '~retired', OTHER = '~other';
const date = (d, options) => new Date(d + 'T00:00Z').toLocaleDateString('en-GB', { timeZone: 'UTC', ...options });
const dated = d => date(d, { day: 'numeric', month: 'long', ...(d.slice(0, 4) != today().slice(0, 4) && { year: 'numeric' }) });
const today = () => new Date().toISOString().slice(0, 10);
const time = at => new Date(at).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
const mine = list => project ? list.filter(x => x.project == project) : list;
const cell = (value, chosen, inside, more = '') =>
  `<button class="cell" data-value="${E(value)}" aria-pressed="${value === chosen && !words}" ${more}>${inside}</button>`;
const dots = n => n > 6 ? `<span class="many">${n}</span>` : `<span class="dots">${'<i></i>'.repeat(n)}</span>`;

/* The facts by topic, or first by project, because all topics of all projects are too many. */
function grouped() {
  const groups = new Map();
  for (const f of mine(facts)) {
    const name = f.retired ? RETIRED : project ? f.name.split('/')[0] : f.project;
    if (!groups.has(name)) groups.set(name, []);
    groups.get(name).push(f);
  }
  // Many topics with only one fact make a long list, so they go into one group.
  const single = [...groups].filter(([name, all]) => name != RETIRED && all.length == 1);
  if (project && groups.size > 12 && single.length > 1) {
    single.forEach(([name]) => groups.delete(name));
    if (groups.size > groups.has(RETIRED)) groups.set(OTHER, single.map(([, all]) => all[0]));
  }
  return groups;
}

function topics() {
  const groups = grouped(), last = name => name == OTHER ? 1 : name == RETIRED ? 2 : 0;
  const all = [...groups].map(([name, list]) => [name, list.length]).sort((a, b) => last(a[0]) - last(b[0]) || b[1] - a[1] || (a[0] < b[0] ? -1 : 1));
  return (project ? '<div class="month up"><button class="round key" aria-label="All projects"><svg viewBox="0 0 20 20"><path d="m12 5-5 5 5 5"/></svg></button><span>All projects</span></div>' : '')
    + cell('', topic, '<b>all</b>')
    + all.map(([name, n]) => cell(name, topic, `<b title="${E(label(name))}">${E(project ? label(name) : short(label(name)))}</b>${project ? dots(n) : `<span class="many">${n}</span>`}`)).join('');
}
const label = name => name.replace('~', '');

function byDay() {
  const sums = new Map();
  for (const d of mine(days)) sums.set(d.day, (sums.get(d.day) || 0) + d.messages);
  return sums;
}

function calendar(sums) {
  const all = [...sums.keys()].sort(), first = all[0].slice(0, 7), end = all.at(-1).slice(0, 7);
  if (!month || month < first || month > end) month = day.slice(0, 7);
  const start = new Date(month + '-01T00:00Z'), length = new Date(Date.UTC(start.getUTCFullYear(), start.getUTCMonth() + 1, 0)).getUTCDate();
  const step = (way, name, off, path) => `<button class="round key" data-step="${way}" aria-label="${name}" ${off ? 'disabled' : ''}><svg viewBox="0 0 20 20"><path d="${path}"/></svg></button>`;
  let out = `<div class="month">${step(-1, 'Previous month', month <= first, 'm12 5-5 5 5 5')}<span>${date(month + '-01', { month: 'long', year: 'numeric' })}</span>${step(1, 'Next month', month >= end, 'm8 5 5 5-5 5')}</div>`;
  out += [...'MTWTFSS'].map(d => `<span class="week">${d}</span>`).join('') + '<span></span>'.repeat((start.getUTCDay() + 6) % 7);
  for (let i = 1; i <= length; i++) {
    const d = `${month}-${String(i).padStart(2, '0')}`, n = sums.get(d) || 0;
    const name = `${dated(d)}: ${count(n, 'message')}`;
    out += cell(d, day, i + dots(n > 1200 ? 3 : n > 350 ? 2 : n ? 1 : 0), `title="${name}" aria-label="${name}" ${n ? '' : 'disabled'}`);
  }
  return out;
}

/* Hooks and imports are not decisions of an agent. */
const chosen = op => !/^(hook|import)/.test(op);
const added = list => list.reduce((sum, c) => sum + c.count, 0);
const twoWeeks = () => Array.from({ length: 14 }, (_, i) => new Date(Date.parse(today()) - (13 - i) * 864e5).toISOString().slice(0, 10));

function columns() {
  const list = twoWeeks();
  return list.slice(0, 7).map(d => `<span class="week">${date(d, { weekday: 'narrow' })}</span>`).join('') + list.map(d => {
    const n = added(calls.filter(c => c.day == d)), name = `${dated(d)}: ${count(n, 'call')}`;
    return cell(d, callDay, `<span class="value">${n}</span><i class="bar-of" data-n="${n}"></i>${+d.slice(8)}`, `title="${name}" aria-label="${name}"`);
  }).join('');
}

function projects() {
  const sums = new Map();
  const add = (name, n) => sums.set(name, (sums.get(name) || 0) + n);
  if (view == 'facts') facts.forEach(f => f.retired || add(f.project, 1)); else days.forEach(d => add(d.project, d.messages));
  if (project && !sums.has(project)) sums.set(project, 0);
  const names = [...sums].sort((a, b) => b[1] - a[1]), shorts = names.map(n => short(n[0]));
  const option = ([name, n]) => {
    const s = short(name), label = shorts.filter(x => x == s).length > 1 ? name : s;
    return `<option value="${E(name)}" ${name == project ? 'selected' : ''}>${E(label)} (${n.toLocaleString('en')})</option>`;
  };
  const local = names.filter(n => n[0].startsWith('local/')), rest = names.filter(n => !n[0].startsWith('local/'));
  $('.project select').innerHTML = '<option value="">All projects</option>' + rest.map(option).join('')
    + (local.length ? `<optgroup label="Folders without a repository">${local.map(option).join('')}</optgroup>` : '');
}

function head(number, name) {
  const text = number.toLocaleString('en');
  $('.number').classList.toggle('long', text.length > 3);
  swap($('.number'), text, 46);
  swap($('.name'), name, 14);
}

function press(ms) {
  $$('.views button').forEach(b => {
    const on = b.dataset.view == view;
    b.setAttribute('aria-pressed', on);
    vary(b, '--s', on ? 1 : 0, ms * .7);
    if (on) slide($('.knob'), 'knob', { ...place(b), y: 0 }, ms);
  });
}

function mark(ms) {
  const value = view == 'facts' ? topic : view == 'use' ? callDay : day;
  let on;
  $$('.well .cell').forEach(c => {
    const is = c.dataset.value === value && !words && !(view == 'use' && !value);
    c.setAttribute('aria-pressed', is);
    vary(c, '--s', is ? 1 : 0, ms * .7);
    if (is) on = c;
  });
  slide($('.tile'), 'tile', place(on), ms);
}

/* The well changes only if one of these changes. */
const key = () => [view, project, view == 'sessions' && month, stamp].join(' ');
let shown = '';
function draw(ms = 230) {
  const sums = view == 'sessions' && byDay();
  if (sums && !sums.has(day)) { day = [...sums.keys()].sort().at(-1) || ''; month = day.slice(0, 7); }
  press(ms);
  $('.oldest').hidden = view != 'facts';
  $('.project').hidden = $('.search').hidden = view == 'use';
  $('.search input').placeholder = 'Search ' + (sums ? count([...sums.values()].reduce((a, b) => a + b, 0), 'message') : count(mine(facts).filter(f => !f.retired).length, 'fact'));
  if (key() == shown) mark(ms); else drawWell(ms);
  if (words) view == 'facts' ? findFacts() : findMessages();
  else ({ facts: showFacts, sessions: open ? showSession : showDay, use: showUse })[view]();
}

function drawWell(fade) {
  const well = $('.well'), inside = view == 'facts' ? topics() : view == 'use' ? columns() : day && calendar(byDay());
  projects();
  well.hidden = !inside;
  well.className = 'well ' + { facts: project ? 'topics' : 'topics wide', sessions: 'days', use: 'calls' }[view];
  well.innerHTML = '<i class="tile"></i>' + inside;
  const top = Math.max(1, ...[...$$('.bar-of')].map(b => +b.dataset.n));
  $$('.bar-of').forEach(b => { b.style.height = b.dataset.n / top * 46 + 'px'; });
  shown = key();
  boxes.tile = null;
  mark(0);
  stick();
  if (fade) appear(well);
}

/* The list */
const list = $('.list');
let turn = 0, goal = -1; /* The place to scroll to when the new list is there. */
function fill(html, name = '') {
  turn++;
  list.className = 'list ' + name;
  list.innerHTML = html;
  if (goal >= 0) scrollTo(0, goal);
  goal = -1;
  appear(list);
}
async function wait(name, ask, show) {
  const mine = ++turn;
  try {
    const answer = await get(name, ask);
    if (mine == turn) show(answer);
  } catch (e) {
    console.error(e);
    if (mine == turn) fill('<p class="note">The server did not give an answer. <button data-act="reload">Load the page again</button></p>');
  }
}

function lit(text, found) {
  if (!found?.length) return E(text);
  const any = new RegExp(`(${found.map(w => w.replace(/[^\w]/g, '\\$&')).join('|')})`, 'gi');
  return text.split(any).map((part, i) => i % 2 ? `<mark>${E(part)}</mark>` : E(part)).join('');
}

function factCard(f, found) {
  const [first, ...rest] = f.name.split('/'), name = rest.length ? `<span>${E(first)}/</span>${E(rest.join('/'))}` : E(first);
  const also = found?.some(w => !(f.name + ' ' + f.text).toLowerCase().includes(w)) ? `<p class="terms">Search words: ${lit(f.terms, found)}</p>` : '';
  return `<article class="fact" data-project="${E(f.project)}" data-name="${E(f.name)}"><h3>${name}</h3><p>${lit(f.text, found)}</p>${also}<div class="more">
    <span>${f.retired ? 'Retired' : 'Checked'} ${dated(f.checked)}</span>${project ? '' : `<span>${E(short(f.project))}</span>`}
    ${f.rev > 1 ? `<button data-act="changes" aria-expanded="false">Show ${f.rev == 2 ? 'the change' : count(f.rev - 1, 'change')}</button>` : ''}</div></article>`;
}
const sorted = all => oldest ? [...all].sort((a, b) => a.checked < b.checked ? -1 : a.checked > b.checked ? 1 : 0) : all;
const where = () => project ? 'this project' : 'the memory';

function showFacts() {
  // A link can contain a topic that is now in the group "other".
  const all = topic && grouped().get(topic) || mine(facts).filter(f => !f.retired && (!topic || f.name.split('/')[0] == topic));
  head(all.length, E(label(topic)) || (all.length == 1 ? 'fact' : 'facts'));
  fill(all.length ? sorted(all).map(f => factCard(f)).join('') : `<p class="note">There are no facts in ${where()} yet. Agents save them when they make a decision.</p>`);
}

function findFacts() {
  const found = words.toLowerCase().split(/[^\p{L}\p{N}_.-]+/u).filter(Boolean);
  const all = mine(facts).filter(f => !f.retired && found.every(w => `${f.name} ${f.text} ${f.terms}`.toLowerCase().includes(w)));
  head(all.length, all.length == 1 ? 'result' : 'results');
  fill((all.length ? sorted(all).map(f => factCard(f, found)).join('') : '<p class="note">No fact contains all these words.</p>')
    + '<p class="note"><button data-act="sessions">Search the old sessions for these words</button></p>');
}

function showDay() {
  if (!day) { head(0, 'messages'); fill('<p class="note">There are no old sessions in this project.</p>'); return; }
  head(+day.slice(8), date(day, { weekday: 'long' }));
  wait('day', { day }, all => {
    const those = mine(all);
    fill(`<p class="note">${count(added(those.map(s => ({ count: s.messages }))), 'message')} in ${count(those.length, 'session')}</p>` + those.map(s => `<article class="fact">
      <h3>${E(harness[s.harness] || s.harness)} <span>on ${E(s.machine)}</span></h3><p>${E(s.text)}</p>
      <div class="more"><span>${time(s.at)}</span><span>${count(s.messages, 'message')}</span>${project ? '' : `<span>${E(short(s.project))}</span>`}<a href="#session/${s.id}">Read</a></div></article>`).join(''));
  });
}

function findMessages() {
  wait('search', { q: words, project }, ({ all, hits }) => {
    head(hits.length, hits.length == 1 ? 'result' : 'results');
    const note = !hits.length ? 'No old message contains these words. Try different words.' : !all ? 'No message contains all the words. These contain some of them.' : hits.length == 40 ? 'The best 40 results' : '';
    fill((note && `<p class="note">${note}</p>`) + hits.map(m => `<article class="fact"><h3>${who(m)} <span>${dated(m.day)}</span></h3>
      <p>${E(m.text.replace(/\s+/g, ' ')).replaceAll('\u0001', '<mark>').replaceAll('\u0002', '</mark>')}</p>
      <div class="more"><span>${E(short(m.project))}</span><a href="#session/${m.id}">Read</a></div></article>`).join(''));
  });
}

const who = m => m.role == 'user' ? 'You' : m.role == 'agent' ? 'Another agent' : E(harness[m.harness] || m.harness);
const message = m => `<article class="message ${E(m.role)}" data-id="${m.id}"><header>${who(m)} ${time(m.at)}</header><div>${E(m.text)}${m.cut ? '…' : ''}</div>${m.cut ? '<button class="plain" data-act="all">Show the complete message</button>' : ''}</article>`;

function showSession() {
  wait('session', { id: open }, ({ session: s, messages }) => {
    day = s.day;
    month = day.slice(0, 7);
    if (key() == shown) mark(230); else drawWell();
    head(+day.slice(8), date(day, { weekday: 'long' }));
    fill(`<div class="top"><button class="round key" data-act="back" aria-label="Back"><svg viewBox="0 0 20 20"><path d="m12 5-5 5 5 5"/></svg></button>
      <div><h2>${E(harness[s.harness] || s.harness)} on ${E(s.machine)}</h2><span>${E(short(s.project))}, ${count(s.messages, 'message')}</span></div></div>
      ${messages[0].id > s.first ? '<button class="plain" data-act="earlier">Show earlier messages</button>' : ''}${messages.map(message).join('')}
      ${messages.at(-1).id < s.last ? '<button class="plain" data-act="later">Show more messages</button>' : ''}`, 'reading');
    list.session = s;
    scrollTo(0, Math.max(0, list.offsetTop - 14 - (wide.matches ? list.offsetTop : 0)));
    end.disconnect();
    const more = $('[data-act=later]');
    if (more) end.observe(more);
  });
}

async function more(button, before) {
  if (button.disabled) return;
  button.disabled = true;
  const all = list.querySelectorAll('.message'), edge = before ? all[0] : all[all.length - 1], s = list.session, mine = turn;
  try {
    const { messages } = await get('session', before ? { id: edge.dataset.id, before } : { id: +edge.dataset.id, after: 1 });
    if (mine != turn) return;
    const html = messages.map(message).join(''), at = edge.getBoundingClientRect().top;
    edge.insertAdjacentHTML(before ? 'beforebegin' : 'afterend', html);
    if (before ? messages[0].id <= s.first : messages.at(-1).id >= s.last) button.remove();
    else if (!before) { end.unobserve(button); end.observe(button); }
    if (before) scrollBy(0, edge.getBoundingClientRect().top - at);
  } catch (e) { console.error(e); }
  button.disabled = false;
}
/* Reads the next messages before the reader comes to the end. */
const end = new IntersectionObserver(seen => { for (const s of seen) if (s.isIntersecting) more(s.target); }, { rootMargin: '600px' });

function showUse() {
  const all = callDay ? calls.filter(c => c.day == callDay) : calls;
  const n = (...ops) => added(all.filter(c => ops.includes(c.op)));
  const total = added(all);
  head(total, `${total == 1 ? 'call' : 'calls'}<span>${callDay ? dated(callDay) : 'in 14 days'}</span>`);
  const card = (name, sum, text) => `<article class="fact"><h3>${name} <span class="count">${sum.toLocaleString('en')}</span></h3><p>${text}</p></article>`;
  const machines = new Map();
  for (const c of all) machines.set(c.key, (machines.get(c.key) || 0) + c.count);
  fill((total ? '' : `<p class="note">No agent used the memory ${callDay ? 'on this day' : 'in the last 14 days'}.</p>`)
    + card('Searched the facts', n('find', 'find (empty)'), `${n('find')} with a result, ${n('find (empty)')} without`)
    + card('Read facts', n('get', 'list', 'list (empty)'), `${count(n('get'), 'fact')} read, ${count(n('list', 'list (empty)'), 'list')} of names`)
    + card('Searched old sessions', n('history', 'history (empty)'), `${n('history')} with a result, ${n('history (empty)')} without`)
    + card('Saved facts', n('put', 'retire'), `${n('put')} saved or checked, ${n('retire')} retired`)
    + [...machines].sort((a, b) => b[1] - a[1]).map(([name, sum]) => card(`From ${E(name)}`, sum, `${Math.round(sum / total * 100)}% of the calls`)).join('')
    + '<p class="note">The count contains only calls that agents decided to make. It does not contain hooks and imports.</p>');
}

/* The changes of one fact */
function difference(a, b) {
  const A = a.split(/(?<=\s)/), B = b.split(/(?<=\s)/), L = Array.from({ length: A.length + 1 }, () => new Uint16Array(B.length + 1));
  const same = (i, j) => A[i].trim() == B[j].trim();
  for (let i = A.length - 1; i >= 0; i--) for (let j = B.length - 1; j >= 0; j--) L[i][j] = same(i, j) ? 1 + L[i + 1][j + 1] : Math.max(L[i + 1][j], L[i][j + 1]);
  const parts = [];
  const add = (kind, text) => parts.at(-1)?.[0] == kind ? parts.at(-1)[1] += text : parts.push([kind, text]);
  for (let i = 0, j = 0; i < A.length || j < B.length;) {
    if (i < A.length && j < B.length && same(i, j)) { add('', B[j++]); i++; }
    else if (j >= B.length || i < A.length && L[i + 1][j] >= L[i][j + 1]) add('del', A[i++]);
    else add('ins', B[j++]);
  }
  return parts.map(([kind, text]) => kind ? `<${kind}>${E(text.trimEnd())}</${kind}> ` : E(text)).join('');
}

async function changes(button) {
  const card = button.closest('.fact'), old = card.querySelector('.changes');
  const size = (el, from, to, done) => go(el, 200, e => {
    el.style.height = (from + (to - from) * e).toFixed(0) + 'px';
    el.style.opacity = (to ? e : 1 - e).toFixed(2);
  }, done);
  button.name ||= button.textContent;
  if (old) {
    button.setAttribute('aria-expanded', false);
    button.textContent = button.name;
    size(old, old.offsetHeight, 0, () => old.remove());
    return;
  }
  if (button.disabled) return;
  button.disabled = true;
  try {
    const all = await get('revisions', { project: card.dataset.project, name: card.dataset.name });
    const html = all.map((r, i) => {
      const before = all[i + 1], word = !before ? 'Saved' : r.retired ? 'Retired' : before.retired ? 'Restored' : 'Changed';
      return `<div><h4>${word} ${dated(r.day)} from ${E(r.key)}</h4>${!before ? E(r.text) : before.text == r.text ? 'The text stayed the same.' : difference(before.text, r.text)}</div>`;
    }).join('');
    card.insertAdjacentHTML('beforeend', `<div class="changes">${html}</div>`);
    const fresh = card.lastElementChild;
    size(fresh, 0, fresh.offsetHeight, () => { fresh.style.height = ''; });
    button.setAttribute('aria-expanded', true);
    button.textContent = 'Hide';
  } catch (e) { console.error(e); }
  button.disabled = false;
}

/* The address holds the view, so that a link, a reload and the back button work. */
history.scrollRestoration = 'manual';
const wide = matchMedia('(min-width: 800px)');
let visits = 0, back = 0;
function route(moved) {
  const [name, value = ''] = decodeURIComponent(location.hash.slice(1)).split('/');
  const was = open;
  view = name == 'use' ? 'use' : name.startsWith('session') ? 'sessions' : 'facts';
  open = name == 'session' ? +value : 0;
  if (view == 'facts') topic = value;
  if (view == 'use') callDay = value;
  if (name == 'sessions' && value) { if (value != day) month = value.slice(0, 7); day = value; }
  if (open && !was) back = scrollY;
  if (was && !open) goal = back; else if (moved && !open && wide.matches) goal = 0;
  draw();
}
function visit(to, replace) {
  history[replace ? 'replaceState' : 'pushState'](null, '', '#' + to);
  if (!replace) visits++;
  route(true);
}
/* A link to a session also comes here. */
addEventListener('popstate', () => { if (!open && location.hash.startsWith('#session/')) visits++; route(); });

function clear() { words = $('.search input').value = ''; }

$('.views').onclick = e => {
  const to = e.target.dataset.view;
  if (!to) return;
  if (to == 'use') clear();
  visit(to == 'facts' ? 'facts/' + topic : to == 'use' ? 'use' : 'sessions/' + day);
};
$('.well').onclick = e => {
  const step = e.target.closest('[data-step]'), b = e.target.closest('.cell');
  if (step) {
    const [y, m] = month.split('-').map(Number);
    month = new Date(Date.UTC(y, m - 1 + +step.dataset.step)).toISOString().slice(0, 7);
    // The list must follow the month, so select its last day with messages.
    const last = [...byDay().keys()].filter(d => d.startsWith(month)).sort().at(-1);
    if (last) { clear(); visit('sessions/' + last, !open); } else drawWell(true);
    const next = $(`[data-step="${step.dataset.step}"]`);
    (next.disabled ? $('[data-step]:not([disabled])') : next)?.focus({ preventScroll: true });
  } else if (e.target.closest('.up')) {
    clear();
    choose('');
  } else if (b && !b.disabled) {
    clear();
    const value = b.dataset.value;
    if (view == 'facts' && !project && value && value != RETIRED) choose(value);
    else visit(view == 'facts' ? 'facts/' + value : view == 'use' ? (value == callDay ? 'use' : 'use/' + value) : 'sessions/' + value, true);
  }
};
$('.oldest').onclick = e => {
  oldest = !oldest;
  e.currentTarget.setAttribute('aria-pressed', oldest);
  vary(e.currentTarget, '--p', oldest ? 1 : 0, 120);
  words ? findFacts() : showFacts();
};
function choose(name) {
  project = name;
  try { localStorage.project = project; } catch { /* The choice then stays only for this visit. */ }
  topic = '';
  if (open || view == 'facts') visit(view == 'facts' ? 'facts/' : 'sessions/' + day, true); else draw();
}
$('.project select').onchange = e => choose(e.target.value);
let typed;
const search = () => {
  clearTimeout(typed);
  words = $('.search input').value.trim();
  if (open) visit('sessions/' + day, true); else draw();
};
$('.search input').oninput = () => { clearTimeout(typed); typed = setTimeout(search, view == 'facts' ? 60 : 300); };
$('.search').onsubmit = e => { e.preventDefault(); search(); };
list.onclick = async e => {
  const b = e.target.closest('[data-act]');
  if (!b) return;
  const act = b.dataset.act;
  if (act == 'changes') changes(b);
  if (act == 'reload') location.reload();
  if (act == 'sessions') visit('sessions/' + day);
  if (act == 'earlier') more(b, 1);
  if (act == 'later') more(b);
  if (act == 'back') { if (visits) { visits--; history.back(); } else visit('sessions/' + day); }
  if (act == 'all') {
    const card = b.closest('.message');
    try {
      card.querySelector('div').textContent = (await get('message', { id: card.dataset.id }))[0].text;
      b.remove();
    } catch (e) { console.error(e); }
  }
};

/* A fast tap also shows the complete press. */
const button = e => e.target.closest?.('.key, .cell, .more button, .more a');
let down, since;
addEventListener('pointerdown', e => { down = button(e); since = performance.now(); if (!down?.disabled) vary(down, '--p', 1, 70); });
for (const type of ['pointerup', 'pointercancel']) addEventListener(type, () => {
  const b = down;
  down = null;
  if (b) setTimeout(() => { if (!b.matches('.oldest[aria-pressed=true]')) vary(b, '--p', 0, 200); }, Math.max(0, 100 - performance.now() + since));
});
addEventListener('pointerover', e => { if (e.pointerType == 'mouse') vary(button(e), '--h', 1, 100); });
addEventListener('pointerout', e => vary(button(e), '--h', 0, 170));

/* A card that is higher than the window stops when its lower edge is visible. */
function stick() {
  const card = $('.card'), edge = parseFloat(getComputedStyle($('main')).paddingTop);
  document.documentElement.style.setProperty('--stick', Math.min(edge, innerHeight - card.offsetHeight - edge) + 'px');
}
new ResizeObserver(() => { stick(); if (shown) { press(0); mark(0); } }).observe($('.card'));
addEventListener('resize', stick);

async function load() {
  const [f, d, c] = await Promise.all([get('facts'), get('days'), get('use')]);
  const same = JSON.stringify([f, d, c]);
  if (same == load.same) return false;
  load.same = same;
  [facts, days, calls] = [f, d, c.filter(c => chosen(c.op))];
  stamp++;
  return true;
}
load().then(() => document.fonts.load('300 96px Jost')).catch(e => { if (!stamp) throw e; }).then(() => route(), e => {
  console.error(e);
  fill('<p class="note">The server did not give an answer. <button data-act="reload">Load the page again</button></p>');
});
/* Shows new facts when the reader comes back to the page. */
addEventListener('visibilitychange', () => { if (!document.hidden && stamp && !open) load().then(fresh => { if (fresh) draw(0); }, console.error); });
