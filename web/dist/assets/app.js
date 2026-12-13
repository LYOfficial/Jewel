/* SPDX-License-Identifier: GPL-3.0-or-later */
(function () {
  const state = { repositories: [], tasks: [], runs: [], status: null, error: null };
  const esc = (value) => String(value ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  async function api(path, options) {
    const response = await fetch(path, { headers: { 'content-type': 'application/json' }, ...options });
    const body = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(body.error || `HTTP ${response.status}`);
    return body;
  }
  async function load() {
    try {
      const [status, repositories, tasks, runs] = await Promise.all([
        api('/api/v1/status'), api('/api/v1/repositories'), api('/api/v1/tasks'), api('/api/v1/runs')
      ]);
      state.status = status; state.repositories = repositories.items || []; state.tasks = tasks.items || []; state.runs = runs.items || []; state.error = null;
    } catch (error) { state.error = error.message; }
    render();
  }
  function nav(active) {
    return `<aside class="side"><a class="brand" href="#/">◇ Jewel</a><nav>${[['/', '⌂ 工作台'], ['/runs', '◉ Runs'], ['/repos', '▣ 仓库'], ['/servers', '⌁ 服务器'], ['/models', '✦ 模型'], ['/deploys', '↗ 部署']].map(([href, label]) => `<a class="${active === href ? 'active' : ''}" href="#${href}">${label}</a>`).join('')}</nav><div class="side-foot">Rust core · SQLite WAL</div></aside>`;
  }
  function runRow(run) { return `<a class="run" href="#/runs/${esc(run.id)}"><div><strong>${esc(run.id.slice(0, 8))}</strong><small>Task ${esc(run.task_id.slice(0, 8))} · ${esc(run.updated_at)}</small></div><span class="status ${run.state === 'Succeeded' ? 'ok' : run.state === 'NeedsHuman' ? 'warn' : ''}">${esc(run.state)}</span></a>`; }
  function layout(active, title, content) { document.querySelector('#app').innerHTML = `<div class="app">${nav(active)}<main><header><span>⌘</span><input aria-label="Search" placeholder="搜索仓库、Run 或命令"/><span class="connection">● API 在线</span></header><section class="page"><div class="page-title"><div><span class="eyebrow">JEWEL / ${active === '/' ? 'WORKSPACE' : active.slice(1).toUpperCase()}</span><h1>${title}</h1></div><a class="button" href="#/new-task">＋ 新建 Task</a></div>${state.error ? `<div class="alert">${esc(state.error)}</div>` : ''}${content}</section></main><nav class="bottom"><a href="#/">待办</a><a href="#/runs">Run</a><a href="#/repos">仓库</a><a href="#/servers">服务器</a></nav></div>`; }
  function dashboard() {
    layout('/', '早上好，LY', `<div class="grid"><div class="card stat"><strong>${state.runs.filter((r) => !['Succeeded', 'RolledBack', 'Cancelled'].includes(r.state)).length}</strong><span>运行中的 Run</span></div><div class="card stat"><strong>${state.runs.filter((r) => r.state === 'NeedsHuman').length}</strong><span>待我处理</span></div><div class="card stat"><strong>${state.tasks.length}</strong><span>任务总数</span></div><div class="card stat"><strong>${state.repositories.length}</strong><span>仓库</span></div></div><div class="split"><div class="card"><div class="card-head"><h2>我的 Run</h2><a href="#/runs">查看全部</a></div>${state.runs.length ? state.runs.slice(0, 8).map(runRow).join('') : '<div class="empty">还没有 Run。创建一个 Task 开始。</div>'}</div><div class="card"><h2>系统状态</h2><div class="health"><span class="dot"></span><div><strong>Jewel API 在线</strong><small>${esc(state.status?.version || '')} · SQLite WAL</small></div></div><div class="health"><span class="dot"></span><div><strong>持久化已启用</strong><small>Task、Run 与事件可回放</small></div></div></div></div>`);
  }
  function runs() { layout('/runs', 'Runs', `<div class="card"><div class="card-head"><h2>全部运行</h2><span class="muted">${state.runs.length} 条记录</span></div>${state.runs.length ? state.runs.map(runRow).join('') : '<div class="empty">暂无运行记录</div>'}</div>`); }
  function repos() { layout('/repos', '仓库', `<div class="card"><div class="card-head"><h2>Repositories</h2><a class="button small" href="#/new-repo">＋ 新建仓库</a></div>${state.repositories.length ? state.repositories.map((r) => `<div class="repo"><div class="avatar">${esc(r.name[0].toUpperCase())}</div><div><strong>${esc(r.owner)} / ${esc(r.name)}</strong><small>${esc(r.visibility)} · 默认分支 ${esc(r.default_branch)}</small></div></div>`).join('') : '<div class="empty">暂无仓库</div>'}</div>`); }
  function formPage(kind) {
    const repo = kind === 'task' ? `<label>仓库<select id="repo">${state.repositories.map((r) => `<option value="${esc(r.owner)}/${esc(r.name)}">${esc(r.owner)} / ${esc(r.name)}</option>`).join('')}</select></label>` : '';
    layout(kind === 'task' ? '/' : '/repos', kind === 'task' ? '新建 Task' : '新建仓库', `<div class="card form"><form id="form"><label>标题<input id="title" required maxlength="200" placeholder="${kind === 'task' ? '例如：给 /healthz 增加版本号' : '例如：api'}"/></label>${repo || '<label>所有者<input id="owner" required value="acme"/></label><label>仓库名<input id="name" required/></label>'}<label>${kind === 'task' ? '描述' : '可见性'}${kind === 'task' ? '<textarea id="description" rows="5" placeholder="描述目标、验收条件和约束"></textarea>' : '<select id="visibility"><option>private</option><option>internal</option><option>public</option></select>'}</label><div class="form-actions"><a href="#/" class="button secondary">取消</a><button class="button" type="submit">创建</button></div></form></div>`);
    document.querySelector('#form').addEventListener('submit', async (event) => { event.preventDefault(); try { if (kind === 'task') { const [owner, repository] = document.querySelector('#repo').value.split('/'); const task = await api('/api/v1/tasks', { method: 'POST', body: JSON.stringify({ owner, repository, title: document.querySelector('#title').value, description: document.querySelector('#description').value }) }); await api(`/api/v1/tasks/${task.id}/runs`, { method: 'POST', body: '{}' }); } else await api('/api/v1/repositories', { method: 'POST', body: JSON.stringify({ owner: document.querySelector('#owner').value, name: document.querySelector('#name').value, visibility: document.querySelector('#visibility').value }) }); await load(); location.hash = kind === 'task' ? '#/runs' : '#/repos'; } catch (error) { state.error = error.message; render(); } });
  }
  async function detail(id) { try { const run = await api(`/api/v1/runs/${encodeURIComponent(id)}`); const events = await api(`/api/v1/runs/${encodeURIComponent(id)}/events`); layout('/runs', `Run ${esc(id.slice(0, 8))}`, `<div class="card"><div class="run-summary"><span class="status ${run.state === 'Succeeded' ? 'ok' : ''}">${esc(run.state)}</span><span>Task ${esc(run.task_id)}</span></div><h2>事件时间线</h2><div class="timeline">${events.items.map((event) => `<div class="event"><span>${esc(event.state)}</span><div><strong>${esc(event.message)}</strong><small>${esc(event.created_at)}</small></div></div>`).join('')}</div></div>`); } catch (error) { state.error = error.message; dashboard(); } }
  function render() { const hash = location.hash.slice(1) || '/'; if (hash === '/') dashboard(); else if (hash === '/runs') runs(); else if (hash === '/repos') repos(); else if (hash === '/new-task') formPage('task'); else if (hash === '/new-repo') formPage('repo'); else if (hash.startsWith('/runs/')) detail(hash.slice(6)); else layout('/', '页面不存在', '<div class="card empty">找不到这个页面</div>'); }
  window.addEventListener('hashchange', render); load();
}());
