'use strict';

const $ = (selector) => document.querySelector(selector);
const workspace = $('#workspace');
const modal = $('#dialog');
const keyName = 'rustflow.sessionKey';
const base = 'n8n-nodes-base.';
const ns = 'http://www.w3.org/2000/svg';
const esc = (value) => String(value ?? '').replace(/[&<>"']/g, c => ({
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
})[c]);
const encode = encodeURIComponent;
const pretty = value => JSON.stringify(value, null, 2);
const shortDate = stamp => stamp ? new Date(stamp).toLocaleString('zh-CN',{hour12:false}) : '—';
const symbols = {
  editor:'M5 3h5v5H5z M14 16h5v5h-5z M7.5 8v4h9v4 M4 16h5v5H4z M7 12v4',
  workflows:'M3 4h7l2 3h9v13H3z M3 10h18',
  executions:'M3 11a9 9 0 1 1 2 7 M3 4v7h6 M12 7v5l3 2',
  credentials:'M11 8a5.5 5.5 0 1 1 4 5.3L13 15h-3v3H7v3H3v-5l8-8z M17 7h.01',
  cluster:'M3 3h18v7H3z M3 14h18v7H3z M7 6h1 M7 17h1',
  login:'M13 3h7v18h-7 M3 12h12 M10 7l5 5-5 5',
  logout:'M11 3H4v18h7 M8 12h13 M16 7l5 5-5 5',
  add:'M12 5v14 M5 12h14', minus:'M5 12h14', close:'M5 5l14 14 M19 5L5 19',
  fit:'M4 9V4h5 M15 4h5v5 M4 15v5h5 M15 20h5v-5 M9 9h6v6H9z',
  upload:'M4 15v5h16v-5 M12 16V3 M7 8l5-5 5 5',
  download:'M4 15v5h16v-5 M12 3v13 M7 11l5 5 5-5',
  start:'M6 4l13 8-13 8z', stop:'M5 5h14v14H5z',
  publish:'M12 3 3 20l9-4 9 4z M12 16v-5',
  edit:'M4 16 17 3l4 4-13 13-5 1z M14 6l4 4',
  delete:'M3 6h18 M9 6V3h6v3 M6 7l1 14h10l1-14 M10 10v7 M14 10v7',
  save:'M4 3h13l4 4v14H4z M8 3v6h8V3 M8 21v-8h9v8',
  refresh:'M20 10a8 8 0 1 0-1 6 M20 4v6h-6',
  set:'M4 5h12 M4 12h8 M4 19h6 M14 19l2-5 5-5 2 2-6 6z',
  code:'M8 6l-6 6 6 6 M16 6l6 6-6 6 M14 3l-4 18',
  if:'M5 4v8a5 5 0 0 0 5 5h10 M17 14l3 3-3 3 M5 12l5-5h10 M17 4l3 3-3 3',
  httpRequest:'M3 12a9 9 0 1 0 18 0 9 9 0 1 0-18 0 M3 12h18 M12 3q-8 9 0 18q8-9 0-18',
  postgres:'M4 6a8 3 0 1 0 16 0 8 3 0 1 0-16 0 M4 6v12a8 3 0 0 0 16 0V6 M4 12a8 3 0 0 0 16 0',
  manualTrigger:'M4 3l6 17 2-7 7-2z M13 13l7 7',
  webhook:'M9 7a4 4 0 1 1 7 0 M7 14a4 4 0 1 0 3 5 M17 14a4 4 0 1 1-3 5 M7 18l5-10 5 10z',
  scheduleTrigger:'M3 12a9 9 0 1 1 18 0 9 9 0 1 1-18 0 M12 7v5l4 2',
  noOp:'M3 12h18 M15 6l6 6-6 6',
};
const icon = name => `<svg class="icon" aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="${symbols[name]}"/></svg>`;
const btn = (action, label, symbol, style = '', data = '') =>
  `<button type="button" class="${style}" data-action="${action}" ${data}>${symbol ? icon(symbol) : ''}${label}</button>`;
const tool = (action, title, symbol, data = '') => btn(action, '', symbol, 'icon', `title="${title}" aria-label="${title}" ${data}`);
const options = (list, current) => list.map(([id,name]) =>
  `<option value="${esc(id)}" ${String(id) === String(current) ? 'selected' : ''}>${esc(name)}</option>`).join('');
const labels = {workflows:'工作流', editor:'编辑器', executions:'执行记录', credentials:'凭据', cluster:'集群'};
const nodes = Object.create(null);
const kind = node => node.type.startsWith(base) ? node.type.slice(base.length) : node.type;
function logo(type) {
  const name = nodes[type].icon || type;
  return `<span class="node-logo ${esc(type)}">${icon(Object.hasOwn(symbols,name)? name : 'editor')}</span>`;
}
const uuid = () => crypto.randomUUID?.() ?? 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g,
  c => ((crypto.getRandomValues(new Uint8Array(1))[0] & (c === 'x' ? 15 : 3)) | (c === 'x' ? 0 : 8)).toString(16));

function newNode(type, position) {
  const spec = nodes[type];
  const parameters = JSON.parse(JSON.stringify(spec.defaults),(_,v)=>v==='$uuid'?uuid():v);
  return {id:uuid(), type:spec.type, typeVersion:spec.version, position, name:spec.title, parameters};
}
const link = name => ({node:name, type:'main', index:0});
function blank(starter = false) {
  const trigger = newNode('manualTrigger',[0,0]);
  const wf = {name:'未命名工作流',nodes:[trigger],connections:{},settings:{executionOrder:'v1'}};
  if (starter) {
    const sql = newNode('postgres',[310,0]);
    wf.nodes.push(sql);
    wf.connections[trigger.name] = {main:[[link(sql.name)]]};
  }
  return wf;
}

let key = sessionStorage.getItem(keyName) || '';
let page = key ? 'workflows' : 'editor';
let wf;
let selected = 1;
let dirty = false;
let credentials = [];
let zoom = 1, pan = [0,0];
let drag, linking, onSubmit, submitBusy = false;
let toastTimeout, pageTimer, runTimer;
let filterId = '', cursorHistory = [''], nextCursor, requestNumber = 0;
let lastRun;
const small = () => window.matchMedia('(max-width:850px)').matches;
function toast(text, failure = false) {
  const el = $('#toast');
  el.textContent = text;
  el.className = failure ? 'failure' : '';
  el.hidden = false;
  clearTimeout(toastTimeout);
  toastTimeout = setTimeout(()=> el.hidden = true, failure ? 6500 : 3000);
}
function report(error) {
  if (modal.open) {
    const el = $('#dialog-error');
    el.hidden = false;
    el.textContent = error.message;
    el.scrollIntoView({block:'nearest'});
  } else toast(error.message, true);
}
async function api(path, method = 'GET', body, token = key) {
  const headers = {'X-N8N-API-KEY':token};
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  let res;
  try {
    res = await fetch('/api/v1'+path, {method, headers, body:JSON.stringify(body), redirect:'error', signal:AbortSignal.timeout(35000)});
  } catch (e) {
    throw new Error(e.name === 'TimeoutError' ? '请求超时。请刷新确认操作结果。' : '无法连接 Master，请检查网络和服务状态。');
  }
  const text = await res.text();
  let data;
  if (text) {
    try { data = JSON.parse(text); } catch { throw new Error('服务响应异常（HTTP '+res.status+'）'); }
  }
  if (!res.ok) {
    if (res.status === 401 && token === key) {
      sessionStorage.removeItem(keyName);
      key = '';
      sessionBar();
    }
    throw new Error(res.status === 401 ? 'API Key 无效，请重新连接。' : data?.message || data?.error || 'HTTP '+res.status);
  }
  return data;
}

function dialog(title, content, submit, handler, wide = false, danger = false) {
  clearTimeout(runTimer);
  modal.className = wide ? 'wide' : '';
  modal.innerHTML = `<form>
    <div class="split modal-header"><h2 id="dialog-title">${esc(title)}</h2>${tool('close','关闭','close')}</div>
    <div class="content stack">${content}<div role="alert" class="alert error" id="dialog-error" hidden></div></div>
    ${submit ? `<footer>${btn('close','取消')}<button type="submit" class="${danger ? 'warn':'primary'}">${esc(submit)}</button></footer>` : ''}
  </form>`;
  onSubmit = handler;
  if (!modal.open) modal.showModal();
  modal.scrollTop = 0;
  modal.querySelector('[autofocus]')?.focus();
}
modal.onclose = () => {
  if (modal.open) return;
  clearTimeout(runTimer);
  modal.replaceChildren();
  onSubmit = null;
};
modal.onsubmit = async e => {
  e.preventDefault();
  if (!onSubmit || submitBusy) return;
  const form = e.target;
  const submit = form.querySelector('[type=submit]');
  submitBusy = true;
  submit.disabled = true;
  $('#dialog-error').hidden = true;
  try {
    await onSubmit(Object.fromEntries(new FormData(form)));
    if (modal.open && form.isConnected) modal.close();
  } catch (err) { report(err); }
  finally { submit.disabled = false; submitBusy = false; }
};
function confirmAction(title, body, action, handler) {
  dialog(title, `<p style="overflow-wrap:anywhere">${esc(body)}</p>`, action, handler, false, true);
}
function sessionBar() {
  $('#connection').innerHTML = key ? btn('disconnect','断开','logout','online') : btn('login','连接','login');
  $('#notice').innerHTML = key ? '' : `<div class="split"><div class="row"><strong>RustFlow</strong><span>离线编辑中，连接 Master 即可保存、发布和执行工作流。</span></div>${btn('login','连接 Master','login')}</div>`;
}
function login(next) {
  dialog('连接 Master', `<p class="muted">连接到 ${esc(location.host)}，密钥仅保存在此标签页的会话中。</p>
    <label>API Key<input name="key" type="password" placeholder="X-N8N-API-KEY" required autofocus autocomplete="off"></label>`, '连接', async form => {
    const token = form.key.trim();
    if (!token) throw new Error('请填写 API Key。');
    await api('/cluster','GET',undefined,token);
    sessionStorage.setItem(keyName,token);
    key = token;
    sessionBar();
    modal.close();
    await loadCredentials();
    if (page === 'editor') { inspector(); fit(); }
    if (next) await next();
    else if (page !== 'editor') await loadPage();
    else toast('已连接 Master');
  });
}
async function loadCredentials() {
  const all = [];
  let cursor = null;
  do {
    const res = await api('/credentials?limit=100'+(cursor ? '&cursor='+encode(cursor) : ''));
    all.push(...res.data);
    cursor = res.nextCursor;
  } while (cursor);
  credentials = all;
}
function showCredential({type:chosen}={}) {
  const type = page==='editor' ? credentialKind(wf.nodes[selected], nodes[kind(wf.nodes[selected])]) : chosen || 'postgres';
  if (type === 'httpBasicAuth' || type === 'httpHeaderAuth' || type === 'httpQueryAuth') return httpCredentialDialog(type);
  const mysql = type === 'mySql';
  dialog(mysql?'新建 MySQL 凭据':'新建 PostgreSQL 凭据', `
    <label>名称<input name="name" required autofocus placeholder="业务数据库"></label>
    <div class="row">
      <label>主机<input name="host" required placeholder="db.example.com"></label>
      <label class="mini">端口<input name="port" type="number" value="${mysql ? 3306 : 5432}" required min="1" max="65535"></label>
    </div>
    <div class="row">
      <label>数据库<input name="database" required></label>
      <label>用户名<input name="user" required autocomplete="off"></label>
    </div>
    <label>密码<input name="password" type="password" autocomplete="new-password"></label>
    <label>TLS<select name="ssl">
      <option value="require">强制加密并校验证书</option>
      ${mysql?'':'<option value="allow">优先加密，允许回退</option>'}
      <option value="disable">禁用（仅限可信网络）</option>
    </select></label>
    <details ${mysql ? "hidden" : ""}><summary>自定义证书（可选）</summary><div class="stack">
      <label>CA 证书<textarea name="caCertificate" placeholder="PEM" spellcheck="false"></textarea></label>
      <label>客户端证书<textarea name="clientCertificate" placeholder="PEM" spellcheck="false"></textarea></label>
      <label>客户端私钥<textarea name="clientPrivateKey" placeholder="PEM" autocomplete="off" spellcheck="false"></textarea></label>
    </div></details>
    <small>主机地址需可由 Worker 访问。建议使用仅具有业务表所需权限的独立账号。</small>`,
  '保存凭据', async ({name, ...data}) => {
    data.port = Number(data.port);
    if(mysql) data.ssl=data.ssl==='require';
    for (const field of ['caCertificate','clientCertificate','clientPrivateKey']) if (!data[field]) delete data[field];
    const credential = await api('/credentials','POST',{name:name.trim(),type,data});
    if (page === 'editor') {
      credentials.push({id:credential.id, name:credential.name, type});
      setCredential(credential.id);
      inspector();
    } else await loadPage();
    toast('凭据已保存');
  });
}
function httpCredentialDialog(type) {
  const basic = type === 'httpBasicAuth';
  const header = type === 'httpHeaderAuth';
  dialog(basic?'新建 Basic 认证凭据':(header?'新建请求头凭据':'新建查询参数凭据'), `
    <label>名称<input name="name" required autofocus placeholder="${basic?'内部 API':(header?'X-Api-Key 凭据':'api_key 凭据')}"></label>
    ${basic?`<div class="row">
      <label>用户名<input name="user" required autocomplete="off"></label>
      <label>密码<input name="password" type="password" autocomplete="new-password"></label>
    </div>`:`<div class="row">
      <label>${header?'请求头名称':'参数名称'}<input name="name-value" required placeholder="${header?'X-Api-Key':'api_key'}"></label>
      <label>值<input name="value" type="password" required autocomplete="new-password"></label>
    </div>`}
    <small>${basic?'以 Authorization: Basic 头发送；密码只在执行节点时解密。':(header?'以自定义请求头发送，值不会出现在执行记录里。':'以查询参数发送，值不会出现在执行记录里。')}</small>`,
  '保存凭据', async ({name, 'name-value':pairName, ...data}) => {
    if (!basic) { data.name = pairName; }
    const credential = await api('/credentials','POST',{name:name.trim(),type,data});
    if (page === 'editor') {
      credentials.push({id:credential.id, name:credential.name, type});
      setCredential(credential.id);
      inspector();
    } else await loadPage();
    toast('凭据已保存');
  });
}
function setCredential(id) {
  const node = wf.nodes[selected];
  const match = credentials.find(c => c.id === id);
  if (match) node.credentials = {[match.type]:{id:match.id, name:match.name}};
  else delete node.credentials;
  markDirty();
}

function badge(w) {
  if (w.isArchived) return '<span class="pill">已归档</span>';
  if (w.active && w.activeVersionId && w.activeVersionId !== w.versionId)
    return '<span class="pill draft">有未发布更改</span>';
  if (w.active) return '<span class="pill active">已发布</span>';
  return '<span class="pill">草稿</span>';
}
function editorBar() {
  $('#toolbar').innerHTML = `
    <div class="row heading">
      <button class="ghost" data-action="rename" title="修改工作流名称"><h1 class="clip">${esc(wf.name)}</h1>${icon('edit')}</button>
      ${dirty || !wf.id ? '<span class="pill draft">未保存</span>' : badge(wf)}
    </div>
    <div class="row actions">
      ${wf.active ? btn('deactivate','停用','stop') : ''}
      ${btn('publish','发布','publish','',wf.active && !dirty && wf.activeVersionId === wf.versionId ? 'hidden' : '')}
      ${btn('save','保存','save','', 'title="Ctrl + S"')}
      ${btn('run','执行','start','primary','title="Ctrl + Enter"')}
    </div>`;
}
function markDirty() {
  if (!dirty) {
    dirty = true;
    const badge = $('#toolbar .heading .pill');
    if (badge) {
      badge.className = 'pill draft';
      badge.textContent = '未保存';
      $('#toolbar [data-action=publish]').hidden = false;
    }
  }
}
function renderEditor() {
  editorBar();
  workspace.innerHTML = `
    <div id="canvas">
      <div id="view"><div id="world"><svg id="wires" xmlns="${ns}"></svg><div id="cards"></div></div></div>
      <div class="float add">${btn('add','添加节点','add','dark')}${tool('import','导入工作流 JSON','upload')}${tool('export','导出工作流 JSON','download')}</div>
      <div class="float zoom">${tool('zoom-out','缩小','minus')}<output></output>${tool('zoom-in','放大','add')}${tool('fit','适应画布','fit')}</div>
      <div class="float runs">${btn('history','执行记录','executions','ghost')}</div>
      <div class="float" id="hint" hidden>选择目标节点的输入端口 · Esc 取消</div>
    </div>
    <aside id="inspector" aria-label="节点参数" hidden></aside>`;
  if (small()) selected = -1;
  renderGraph();
  inspector();
  fit();
  $('#view').onwheel = e => {
    e.preventDefault();
    const rect = $('#view').getBoundingClientRect();
    changeZoom(e.deltaY > 0 ? 0.92 : 1.08, e.clientX - rect.left, e.clientY - rect.top);
  };
  $('#view').onpointerdown = pointerDown;
}
function transform() {
  const view = $('#world');
  view.style.transform = `translate(${pan[0]}px,${pan[1]}px) scale(${zoom})`;
  $('#canvas').style.backgroundPosition = pan.map(n => n+'px').join(' ');
  $('#canvas').style.backgroundSize = `${20*zoom}px ${20*zoom}px`;
  $('.zoom output').value = Math.round(zoom*100)+'%';
}
function changeZoom(multiplier, x = $('#view').clientWidth/2, y = $('#view').clientHeight/2) {
  const z = Math.min(2,Math.max(.1,zoom*multiplier));
  pan = pan.map((value,i)=> value + ([x,y][i]-value)*(1-z/zoom));
  zoom = z;
  transform();
}
function fit() {
  const xs = wf.nodes.map(n => n.position[0]), ys = wf.nodes.map(n => n.position[1]);
  const w = $('#view').clientWidth, h = $('#view').clientHeight;
  if (!xs.length) { pan = [w/2-102,h/2-43]; zoom = 1; }
  else {
    const left = Math.min(...xs), top = Math.min(...ys);
    const width = Math.max(...xs) - left + 204, height = Math.max(...ys) - top + 86;
    zoom = Math.max(.1,Math.min(1,(w-68)/width,(h-160)/height));
    pan = [w/2-(left+width/2)*zoom, h/2-(top+height/2)*zoom];
  }
  transform();
}
// 端口数量来自后端目录里的 ports 规则（switch 的输出、merge 的输入都是动态的），
// 编辑、连线、导入校验都用同一套计算，避免"后端能建、画布打不开"。
function paramAt(node, path) {
  return path.split('.').reduce((value,key) => value==null ? undefined : value[key], node.parameters ?? {});
}
function portCount(node, direction) {
  const spec = nodes[kind(node)];
  const rule = (spec.ports ?? {})[direction];
  if (!rule) return direction === 'outputs' ? (spec.outputs ?? ['main']).length : 1;
  // 没写参数时按节点默认值判断（比如 merge 不写 mode 就是 append），
  // 否则画布和后端算出的端口数会不一致。
  const withDefaults = {parameters: spec.defaults ?? {}};
  const val = key => {
    const v = paramAt(node, key);
    return v === undefined ? paramAt(withDefaults, key) : v;
  };
  if (rule.when && Object.entries(rule.when).some(([key,value]) => val(key) !== value))
    return rule.otherwise ?? 1;
  const raw = val(rule.count);
  const seen = Array.isArray(raw) ? raw.length : Number(raw);
  let count = Number.isFinite(seen) ? seen : (rule.default ?? 1);
  count = Math.min(rule.max ?? count, Math.max(rule.min ?? 1, count));
  if (rule.extraWhen && Object.entries(rule.extraWhen).every(([key,value]) => val(key) === value))
    count += 1;
  return count;
}
function outputLabels(node) {
  const spec = nodes[kind(node)];
  const base = spec.outputs ?? ['main'];
  const rules = spec.ports?.outputs?.count === 'rules.values'
    ? (paramAt(node,'rules.values') ?? []) : null;
  const labels = Array.from({length:portCount(node,'outputs')}, (_,port) => {
    const rule = rules?.[port];
    if (rule?.renameOutput && typeof rule.outputKey === 'string' && rule.outputKey) return rule.outputKey;
    return base[Math.min(port, base.length-1)] ?? ('#'+(port+1));
  });
  return node.onError==='continueErrorOutput'?[...labels,'error']:labels;
}
function inputLabels(node) {
  return Array.from({length:portCount(node,'inputs')}, (_,port) => '输入 '+(port+1));
}
function renderGraph() {
  $('#cards').innerHTML = wf.nodes.map((node,i) => {
    const type = kind(node);
    return `<div class="node ${selected === i?'chosen':''} ${node.disabled?'off':''}" data-index="${i}"
        style="left:${node.position[0]}px;top:${node.position[1]}px" tabindex="0" role="group" aria-label="${esc(node.name)}">
      ${logo(type)}
      <div class="grow"><strong class="clip" title="${esc(node.name)}">${esc(node.name)}</strong>
        <small class="clip">${node.disabled ? '已禁用' : esc(nodes[type].caption)}</small></div>
      ${nodes[type].trigger ? '' : inputLabels(node).map((label,port,ports)=>`
        <button class="pin in" style="top:${portY(port,ports.length)}px" data-in-port="${port}" title="${esc(label)} · 接收上游数据" aria-label="${esc(label)}">${
          ports.length>1?`<span>${port+1}</span>`:''}</button>`).join('')}
      ${outputLabels(node).map((label,port,ports)=>`
        <button class="pin out" style="top:${portY(port,ports.length)}px" data-port="${port}" title="${esc(label)} · 连接下游" aria-label="输出 ${esc(label)}">
          ${ports.length>1?`<span>${esc(label)}</span>`:''}</button>`).join('')}
    </div>`;
  }).join('');
  drawEdges();
}
function portY(port,count) {return (port+1)*86/(count+1);}
function outputs(source) {
  return Object.hasOwn(wf.connections,source) ? wf.connections[source]?.main || [] : [];
}
function edges(source) {return outputs(source).flat().filter(Boolean);}
function setEdges(source, list, port=0) {
  const main = outputs(source).slice();
  while(main.length<=port) main.push([]);
  main[port]=list;
  if (main.some(a=>a?.length)) wf.connections = {...wf.connections,[source]:{main}};
  else delete wf.connections[source];
}
function curve(a,b) {
  const pull = Math.max(42,Math.abs(b[0]-a[0])/2);
  const bend = b[0] < a[0] && Math.abs(a[1]-b[1]) < 95 ? 120 : 0;
  return `M${a} C${a[0]+pull},${a[1]+bend} ${b[0]-pull},${b[1]+bend} ${b}`;
}
function drawEdges() {
  const graph = wf.nodes;
  const byName = new Map(graph.map((n,i)=>[n.name,i]));
  const path = graph.map((n,i) => {
    const startAt = port=>[n.position[0]+204,n.position[1]+portY(port,outputLabels(n).length)];
    const wires = outputs(n.name).flatMap((list,port)=>(list||[]).map(e => {
      const start = startAt(port);
      const j = byName.get(e.node);
      if (j == null) return '';
      const pos = graph[j].position;
      const end = [pos[0],pos[1]+portY(Number(e.index ?? 0), portCount(graph[j],'inputs'))];
      const d = curve(start,end);
      const dx = end[0]-start[0];
      const angle = Math.atan2(end[1]-start[1],dx-Math.max(42,dx/2))*180/Math.PI;
      const arrow = dx <= 0 ? '' :
        `<path class="arrow" transform="translate(${(start[0]+end[0])/2} ${(start[1]+end[1])/2}) rotate(${angle})" d="M-3,-5l6 5-6 5"/>`;
      const inPort = Number(e.index ?? 0);
      const many = portCount(graph[j],'inputs') > 1;
      const label = esc('移除连接 '+n.name+' → '+e.node);
      const hint = esc(`移除连接 ${n.name} → ${e.node}${many?`（输入 ${inPort+1}）`:''}`);
      // 一条边由 (源节点, 输出端口, 目标节点, 输入端口) 唯一确定；四个都要带上，
      // 否则同一输出接到同一 Merge 的两个输入端口时，删一条会把两条都删掉。
      // aria-label 保持不带端口号的旧文案，免得已有测试/脚本按它定位时失效；
      // 端口号放在 title 与 data-in-port 上。
      return `<g class="edge" role="button" tabindex="0" aria-label="${label}" title="${hint}" data-action="unlink" data-edge="${i} ${j} ${port} ${inPort}" data-in-port="${inPort}">
        <title>${hint}</title><path class="wire-hit" d="${d}"/><path class="wire" d="${d}"/>${arrow}
      </g>`;
    }));
    if (linking?.from === i) wires.push(`<path class="wire temporary" d="${curve(startAt(linking.port),linking.point)}"/>`);
    return wires.join('');
  }).join('');
  $('#wires').innerHTML = path;
  $('#view').classList.toggle('linking',!!linking);
  $('#hint').hidden = !linking;
}
function point(e) {
  const rect = $('#view').getBoundingClientRect();
  return [(e.clientX-rect.left-pan[0])/zoom,(e.clientY-rect.top-pan[1])/zoom];
}
function usedInputs(target) {
  const used = new Set();
  for (const ports of Object.values(wf.connections))
    for (const list of ports?.main ?? [])
      for (const edge of list ?? [])
        if (edge?.node === target) used.add(Number(edge.index ?? 0));
  return used;
}
// 默认接到第一个空着的输入端口：merge 有 2..10 个输入，不能一律接 0。
function freeInputPort(node) {
  const used = usedInputs(node.name);
  for (let port = 0; port < portCount(node,'inputs'); port++) if (!used.has(port)) return port;
  return 0;
}
// 松手时如果在某个输入端口上，就连到那个端口；否则由 connect 选第一个空位。
function inputPortAt(hit) {
  const pin = hit?.closest?.('.pin.in');
  if (!pin) return undefined;
  const port = Number(pin.dataset.inPort);
  return Number.isInteger(port) ? port : undefined;
}
function connect(from, to, port=linking?.port ?? 0, inPort) {
  const name = wf.nodes[from].name;
  const target = wf.nodes[to].name;
  if (from === to || nodes[kind(wf.nodes[to])].trigger) return toast('请选择其他数据节点。',true);
  const inputs = portCount(wf.nodes[to],'inputs');
  const input = Number.isInteger(inPort) ? inPort : freeInputPort(wf.nodes[to]);
  if (input < 0 || input >= inputs) return toast('目标节点没有这个输入端口。',true);
  const list = outputs(name)[port] || [];
  // 同一目标可以接不同输入端口，同一端口不重复连。
  if (list.some(e => e.node === target && Number(e.index ?? 0) === input)) return;
  const visited = new Set();
  function reachesSource(n) {
    if (visited.has(n)) return false;
    visited.add(n);
    return n === name || edges(n).some(e=> reachesSource(e.node));
  }
  if (reachesSource(target)) return toast('无法添加形成循环的连接。',true);
  setEdges(name,[...list,{...link(target), index:input}],port);
  markDirty();
}
function select(index) {
  const wasOpen = !$('#inspector').hidden;
  selected = index;
  for (const el of document.querySelectorAll('.node')) el.classList.toggle('chosen',Number(el.dataset.index) === selected);
  inspector();
  if (wasOpen !== (index >= 0) && !small()) fit();
}
function pointerDown(e) {
  if (e.button !== 0 || !e.isPrimary || e.target.closest('.edge')) return;
  const card = e.target.closest('.node');
  const i = card ? Number(card.dataset.index) : -1;
  if (linking) {
    if (card) connect(linking.from,i,linking.port,inputPortAt(e.target));
    linking = null;
    drawEdges();
    return;
  }
  if (e.target.closest('.pin.out')) {
    linking = {from:i,port:Number(e.target.dataset.port),point:point(e)};
    drawEdges();
    return;
  }
  if (e.target.closest('.pin.in')) return toast('请先选择上游节点的输出端口。');
  drag = {i, card, x:e.clientX,y:e.clientY, original:i < 0 ? pan : wf.nodes[i].position};
}
document.addEventListener('pointermove', e => {
  if (page !== 'editor' || !e.isPrimary) return;
  if (linking) {
    linking.point = point(e);
    drawEdges();
  }
  if (!drag) return;
  const dx = e.clientX-drag.x, dy = e.clientY-drag.y;
  if (!drag.moved && Math.hypot(dx,dy)<4) return;
  drag.moved = true;
  if (drag.i < 0) {
    pan = [drag.original[0]+dx,drag.original[1]+dy];
    transform();
    return;
  }
  const pos = drag.original.map((v,i) => Math.round((v+[dx,dy][i]/zoom)/10)*10);
  wf.nodes[drag.i].position = pos;
  drag.card.style.left = pos[0]+'px';
  drag.card.style.top = pos[1]+'px';
  markDirty();
  drawEdges();
});
document.addEventListener('pointerup', e => {
  if (page !== 'editor' || !e.isPrimary) return;
  if (linking) {
    const hit = document.elementFromPoint(e.clientX,e.clientY);
    const card = hit?.closest('.node');
    if (card && Number(card.dataset.index) !== linking.from) {
      connect(linking.from,Number(card.dataset.index),linking.port,inputPortAt(hit));
      linking = null;
      drawEdges();
    }
  } else if (drag && !drag.moved) select(drag.i);
  drag = null;
});
document.addEventListener('pointercancel', () => {
  drag = linking = null;
  if (page === 'editor') drawEdges();
});

function addMenu() {
  const current = wf.nodes[selected];
  const ports=current ? outputLabels(current) : [];
  dialog('添加节点', `<input type="search" autofocus id="node-search" placeholder="搜索名称、类型或功能" aria-label="搜索节点">
    ${ports.length>1 ? `<label>连接到「${esc(current.name)}」的输出<select id="from-port">${options(ports.map((p,i)=>[i,p]),0)}</select></label>`:''}
    <div class="catalog">${Object.entries(nodes).map(([type,n]) => btn('insert',
      `${logo(type)}<span><b>${esc(n.caption)}</b><small>${esc(n.desc)}</small></span>`,
      '', 'choice', 'data-type="'+esc(type)+'"')).join('')}</div>
    <small id="no-match" hidden>没有符合条件的节点</small>`,null,null,true);
  $('#node-search').oninput = event=>{
    const q=event.target.value.trim().toLowerCase();
    for (const item of modal.querySelectorAll('.choice')){
      const spec=nodes[item.dataset.type];
      item.hidden=![spec.title,spec.caption,spec.desc,spec.type].join(' ').toLowerCase().includes(q);
    }
    $('#no-match').hidden=!!modal.querySelector('.choice:not([hidden])');
  };
}
function insert(type) {
  const current = wf.nodes[selected];
  const attach = current && !nodes[type].trigger;
  const pos = attach ? [current.position[0]+310,current.position[1]] :
    [Math.min(0,...wf.nodes.map(n=>n.position[0])),0];
  while (wf.nodes.some(n=> Math.abs(n.position[0]-pos[0])<220 && Math.abs(n.position[1]-pos[1])<106)) pos[1] += 150;
  const n = newNode(type,pos);
  for (let i=2; wf.nodes.some(node=>node.name === n.name); i++) n.name = nodes[type].title+' '+i;
  const index = wf.nodes.push(n)-1;
  if (attach) connect(selected,index,Number($('#from-port')?.value||0));
  modal.close();
  markDirty();
  selected = index;
  renderGraph();
  inspector();
  fit();
}
function removeNode() {
  const name = wf.nodes[selected].name;
  confirmAction('删除节点', '删除「'+name+'」及其所有连线？','删除',()=>{
    delete wf.connections[name];
    wf.nodes.splice(selected,1);
    wf.nodes.forEach(n=>outputs(n.name).forEach((list,port)=>setEdges(n.name,(list||[]).filter(e=>e.node!==name),port)));
    markDirty();
    select(-1);
    renderGraph();
  });
}
function renameNode(name) {
  const node = wf.nodes[selected], old = node.name;
  if (name === old) return;
  if (!name || wf.nodes.some(n=>n.name === name)) {
    $('[data-field="name"]').value = old;
    return toast('请填写非空且唯一的节点名称。',true);
  }
  node.name = name;
  const outgoing = outputs(old);
  delete wf.connections[old];
  outgoing.forEach((list,i)=>setEdges(name,list||[],i));
  for (const n of wf.nodes) for (const e of edges(n.name)) if (e.node === old) e.node = name;
  markDirty();
  renderGraph();
}

// A node type may accept several credential kinds (HTTP auth); the one in use
// follows the node's own selector, so keep the resolution in one place.
const credentialKind = (node, spec) => spec.credentials?.length ? (node.parameters?.genericAuthType || spec.credentials[0]) : spec.credential;
const credentialLabel = {httpBasicAuth:'Basic 认证',httpHeaderAuth:'请求头认证',httpQueryAuth:'查询参数认证'};
function credentialPanel(node, spec) {
  const type = credentialKind(node, spec);
  const credential = node.credentials?.[type];
  const ref = typeof credential === 'string' ? {name:credential} : credential;
  const choices=credentials.filter(c=>c.type===type);
  const name = credentialLabel[type] || spec.caption;
  const items = [['','选择 '+name+' 凭据'], ...choices.map(c=>[c.id,c.name])];
  const selectedId = ref?.id || choices.find(c=>c.name===ref?.name)?.id || '';
  if (ref && !items.slice(1).some(([id])=> id === selectedId)) items.push([selectedId || '__imported', (ref.name || ref.id)+' · 待确认']);
  return `<div><label for="pg-credential">${esc(name)}凭据</label>
    <div class="row input-help">
      <select id="pg-credential" data-field="credential">${options(items, ref && !selectedId ? '__imported' : selectedId)}</select>
      ${tool('credential','新建凭据','add')}
    </div></div>`;
}
const readPath = (p,path) => path.split('.').reduce((v,k)=>v?.[k],p);
function writePath(p,path,value) {
  const keys=path.split('.');
  const last=keys.pop();
  if ([...keys,last].some(k=>['__proto__','prototype','constructor'].includes(k))) throw new Error('无效参数路径');
  for(const k of keys) p=p[k]??={};
  if(value===undefined) delete p[last];
  else p[last]=value;
}
const fieldText = v => esc(v && typeof v==='object'?JSON.stringify(v):v);
const comparisonTypes = {
  string:['equals','notEquals','contains','notContains','startsWith','endsWith'],
  number:['gt','gte','lt','lte','equals','notEquals'],
  boolean:['true','false','equals','notEquals'],
  array:['contains','notContains'], object:[]
};
const comparisons = {equals:'等于',notEquals:'不等于',contains:'包含',notContains:'不包含',startsWith:'开头为',endsWith:'结尾为',
  gt:'大于',gte:'大于等于',lt:'小于',lte:'小于等于',true:'为真',false:'为假',empty:'为空',notEmpty:'非空',exists:'存在',notExists:'不存在'};
function collection(field,rows) {
  const cond=field.type==='conditions';
  const entry=(row,i)=>{
    const path=esc(field.name)+'.'+i+'.';
    const attr=key=>'data-param="'+path+key+'"';
    const type=cond?row.operator?.type:row.type;
    const op=row.operator?.operation;
    const ops=[...(comparisonTypes[type]||[]),'exists','notExists','empty','notEmpty'];
    const types=cond?Object.keys(comparisonTypes):['string','number','boolean','object','array','auto','json'];
    const unary=['exists','notExists','empty','notEmpty','true','false'].includes(op);
    return `<div class="mapping">
      <div class="row"><strong>${cond?'条件':'字段'} ${i+1}</strong>
      <select aria-label="类型" ${attr(cond?'operator.type':'type')}>${options(types.map(k=>[k,k]),type)}</select>
      ${tool('remove-row','移除','delete','data-path="'+esc(field.name)+'" data-row="'+i+'"')}</div>
      ${cond?`<input aria-label="左值" ${attr('leftValue')} value="${fieldText(row.leftValue)}" placeholder="={{ $json.value }}">
        <select aria-label="运算符" ${attr('operator.operation')}>${options(ops.map(k=>[k,comparisons[k]]),op)}</select>
        ${unary?'':`<input aria-label="右值" ${attr('rightValue')} value="${fieldText(row.rightValue)}" placeholder="比较值">`}`
      :`<input aria-label="字段名" ${attr('name')} value="${esc(row.name)}" placeholder="字段名">
        <input aria-label="字段值" ${attr('value')} value="${fieldText(row.value)}" placeholder="值或 ={{ $json.field }}">`}
    </div>`;
  };
  return `<div class="mappings"><b>${esc(field.label)}</b>${Array.isArray(rows)?rows.map(entry).join(''):''}
    ${btn('add-row',cond?'添加条件':'添加字段','add','','data-path="'+esc(field.name)+'"')}</div>`;
}
const visible = (field,p) => Object.entries(field.show||{}).every(([key,value])=>readPath(p,key)===value);
function property(field,p) {
  if(!visible(field,p)) return '';
  const {name,type,label,help}=field;
  const raw=readPath(p,name)??field.default;
  const value=name==='workflowId' && raw?.value!=null ? raw.value : raw;
  const data=`data-param="${esc(name)}" data-control="${esc(type)}" ${field.required?'required':''}`;
  if(type==='schedule') return schedulePanel(p);
  if(type==='assignments'||type==='conditions')return collection(field,value);
  if(type==='boolean')return `<label class="check"><input type="checkbox" ${data} ${value?'checked':''}>${esc(label)}</label>`;
  let control;
  if(type==='select')control=`<select ${data}>${options(field.options.map(x=>Array.isArray(x)?x:[x,x]),value)}</select>`;
  else if(['textarea','code','bindings','mapping'].includes(type)){
    control=`<textarea rows="${field.rows||3}" spellcheck="false" class="${type==='code'?'sql':''}" ${data} placeholder="${esc(field.placeholder)}">${fieldText(value)}</textarea>`;
  } else control=`<input ${data} type="${type==='number'?'number':'text'}" value="${fieldText(value)}" placeholder="${esc(field.placeholder)}">`;
  return `<div><label>${esc(label||name)}${control}</label>
    ${help?`<small class="input-help">${esc(help)}</small>`:''}
    ${type==='webhookPath'?`<small id="hook-url">${esc(location.origin)}/webhook/${esc(value)}</small>`:''}</div>`;
}
function changeRows(path,remove) {
  const p=wf.nodes[selected].parameters;
  const rows=readPath(p,path)||[];
  if(remove!==undefined)rows.splice(Number(remove),1);
  else rows.push(path==='conditions.conditions'
    ? {id:uuid(),leftValue:'={{ $json.value }}',operator:{type:'string',operation:'equals'},rightValue:''}
    : {id:uuid(),name:'',value:'',type:'string'});
  writePath(p,path,rows);
  markDirty();inspector();
}
function editProperty(el) {
  const path=el.dataset.param;
  const node=wf.nodes[selected], p=node.parameters;
  let value=el.value;
  if(el.type==='checkbox')value=el.checked;
  if(el.type==='number')value=el.valueAsNumber;
  if(el.dataset.control==='bindings') {
    if(!value.trim())value=undefined;
    else if(value.trim().startsWith('[')) {try {value=JSON.parse(value);}catch{/* incomplete expression */}}
  }
  if(el.dataset.control==='mapping'){
    if(!value.trim()) value=undefined;
    else {
      try {value=JSON.parse(value);} catch {/* server validation rejects incomplete JSON */}
      writePath(p,'workflowInputs.mappingMode','defineBelow');
    }
  } else if(path.endsWith('.rightValue')||path.endsWith('.leftValue')||path.endsWith('.value')){
    const row=readPath(p,path.slice(0,path.lastIndexOf('.')));
    const type=row.operator?.type||row.type;
    if(type==='number'&&value.trim()&&Number.isFinite(Number(value)))value=Number(value);
    if(type==='boolean'&&['true','false'].includes(value))value=value==='true';
  }
  writePath(p,path,value);
  if(el.dataset.control==='webhookPath')$('#hook-url').textContent=location.origin+'/webhook/'+value;
  if(path.endsWith('.operator.type')) {
    const row=readPath(p,path.slice(0,-'.operator.type'.length));
    row.operator.operation=comparisonTypes[value]?.[0]||'exists';
    row.rightValue=value==='number'?0:'';
  }
  if(path.endsWith('.operator.operation') || path.endsWith('.operator.type')){
    const op=readPath(p,path.slice(0,path.lastIndexOf('.')));
    op.singleValue=['true','false','empty','notEmpty','exists','notExists'].includes(op.operation);
  }
  if(path==='mode' && p.language){
    const each=value==='runOnceForEachItem';
    const templates={jsCode:['return $input.all();','return { json: $json };'],pythonCode:['return _items','return _item'],code:['$items','$json']};
    for(const [key,pair] of Object.entries(templates))if(pair.includes(p[key]))p[key]=pair[Number(each)];
  }
  if(el.tagName==='SELECT'||el.type==='checkbox'){
    for(const field of nodes[kind(node)].properties) {
      if(visible(field,p) && field.default!==undefined && readPath(p,field.name)===undefined)
        writePath(p,field.name,p.mode==='runOnceForEachItem' ? ({pythonCode:'return _item',code:'$json'}[field.name] || field.default) : field.default);
    }
    inspector();
  }
  markDirty();
}
function schedulePanel(p) {
  const rules = p.rule?.interval || [];
  const r = rules[0] || {};
  const field = r.field || 'days';
  return `<label>周期<select data-field="period">${options([['seconds','每隔几秒'],['minutes','每隔几分钟'],['hours','每隔几小时'],['days','每隔几天'],['cronExpression','Cron 表达式']],field)}</select></label>
    ${field === 'cronExpression'
      ? `<label>Cron<input data-field="expression" value="${esc(r.expression)}" placeholder="0 9 * * 1-5"></label>`
      : `<label>间隔<input data-field="interval" type="number" min="1" value="${esc(r[field+'Interval'] ?? 1)}"></label>`}
    <label>工作流时区<input data-field="timezone" value="${esc(wf.settings.timezone || 'UTC')}" placeholder="Asia/Shanghai"></label>
    <small>发布后生效。每日间隔为 1 时默认在本地零点运行。自定义时间点可使用 Cron。
    ${rules.length > 1 ? '此处只修改第一条规则，其余规则会保留。' : ''}</small>`;
}
function inspector() {
  const panel = $('#inspector');
  if (!panel) return;
  const n = wf.nodes[selected];
  panel.hidden = !n;
  if (!n) return panel.replaceChildren();
  const type = kind(n);
  const p = n.parameters;
  const toggle = (field,text) => `<label class="check"><input type="checkbox" data-field="${field}" ${n[field]?'checked':''}>${text}</label>`;
  panel.innerHTML = `
    <div class="split"><h3>节点参数</h3><div class="row">${tool('delete-node','删除节点','delete')}${tool('hide','关闭','close')}</div></div>
    <div class="body stack">
      <div class="row">${logo(type)}<div><h2>${esc(nodes[type].caption)}</h2><small>${esc(nodes[type].desc)}</small></div></div>
      <label>节点名称<input data-field="name" value="${esc(n.name)}" maxlength="128"></label>
      ${credentialKind(n,nodes[type]) ? credentialPanel(n,nodes[type]) : ''}
      ${nodes[type].properties.map(field=>property(field,p)).join('')}
      <details><summary>运行设置</summary><div class="stack">
        ${toggle('disabled','禁用节点')}
        <label>执行失败时<select data-field="onError">${options([
          ['stopWorkflow','停止工作流'],['continueRegularOutput','继续传递输入数据'],['continueErrorOutput','从错误端口输出']
        ], n.onError??(n.continueOnFail?'continueRegularOutput':'stopWorkflow'))}</select></label>
        ${toggle('retryOnFail','失败时重试')}
        <div class="stack" id="retry-fields" ${n.retryOnFail?'':'hidden'}>
          <label>最大尝试次数<input type="number" data-field="maxTries" min="1" max="10" value="${esc(n.maxTries??3)}"></label>
          <label>重试间隔（毫秒）<input type="number" data-field="waitBetweenTries" min="0" max="60000" value="${esc(n.waitBetweenTries??1000)}"></label>
          <small>重试可能重复写入数据，请确认操作可安全重复执行。</small>
        </div>
        ${nodes[type].trigger ? '' : toggle('executeOnce','仅处理第一条输入')+toggle('alwaysOutputData','无结果时输出一条空记录')}
      </div></details>
    </div>`;
}
workspace.addEventListener('input', e => {
  const el = e.target, field = el.dataset.field;
  if(el.dataset.param) return editProperty(el);
  if (!field || field === 'name') return;
  const n = wf.nodes[selected], p = n.parameters;
  const v = el.value;
  switch (field) {
    case 'credential': return setCredential(v);
    case 'onError': {
      if(n.onError==='continueErrorOutput' && v!==n.onError){
        const port=nodes[kind(n)].outputs.length;
        if(outputs(n.name)[port]?.length){
          el.value=n.onError;
          return toast('请先移除错误端口的连线。',true);
        }
        const main=outputs(n.name);
        if(main.length>port) main.length=port;
      }
      n.onError=v;
      delete n.continueOnFail;
      linking=null;
      renderGraph();
      break;
    }
    case 'retryOnFail':
      n.retryOnFail=el.checked;
      $('#retry-fields').hidden=!el.checked;
      break;
    case 'maxTries': case 'waitBetweenTries':
      n[field]=el.valueAsNumber;
      break;
    case 'period': {
      const rules = (p.rule ??= {}).interval ??= [];
      rules[0] = v === 'cronExpression' ? {field:v,expression:'0 9 * * 1-5'} : {field:v,[v+'Interval']:1};
      inspector();
      break;
    }
    case 'interval': {
      const r = p.rule.interval[0];
      r[(r.field || 'days')+'Interval'] = Number(v); break;
    }
    case 'expression': p.rule.interval[0].expression = v; break;
    case 'timezone': wf.settings.timezone = v; break;
    case 'disabled': case 'executeOnce': case 'alwaysOutputData':
      n[field] = el.checked;
      renderGraph();
      break;
    default: p[field] = v;
  }
  markDirty();
});
workspace.addEventListener('change', e => {
  if (e.target.dataset.field === 'name') renameNode(e.target.value.trim());
});

function normalize(doc) {
  const object = v => v && typeof v === 'object' && !Array.isArray(v);
  if (typeof doc?.name !== 'string' || !doc.name.trim() || !Array.isArray(doc.nodes) || doc.nodes.length > 128 || !object(doc.connections))
    throw new Error('需要包含 name、nodes 和 connections 的工作流 JSON，最多支持 128 个节点。');
  const seen = new Set();
  doc.nodes.forEach((node,i)=>{
    if (typeof node?.type !== 'string' || !Object.hasOwn(nodes,kind(node)))
      throw new Error('暂不支持的节点类型：'+node?.type);
    if (!node.name || typeof node.name !== 'string' || seen.has(node.name)) throw new Error('节点名称必须非空且不能重复。');
    seen.add(node.name);
    if (!Array.isArray(node.position) || node.position.length !== 2 || !node.position.every(Number.isFinite))
      node.position = [310*i,0];
    node.parameters ??= {};
    const p = node.parameters;
    if (!object(p) || (p.options != null && !object(p.options)))
      throw new Error('节点参数必须是对象。');
    if(kind(node)==='executeWorkflow'){
      p.source??='database';
      (p.options??={}).waitForSubWorkflow??=true;
    }
    if(kind(node)==='set')p.mode??='manual';
    if(kind(node)==='set' && Array.isArray(p.assignments)){
      p.assignments={assignments:p.assignments}; p.includeOtherFields??=true;
    }
    if(kind(node)==='code') {
      p.language??=p.jsCode!=null?'javaScript':p.pythonCode!=null?'pythonNative':p.code!=null?'rhai':'javaScript';
      if(p.language==='python')p.language='pythonNative';
      if(p.language==='javascript')p.language='javaScript';
    }
    if (kind(node) === 'scheduleTrigger' && (!Array.isArray(p.rule?.interval) || !object(p.rule.interval[0])))
      throw new Error('定时触发器缺少时间规则。');
    if (kind(node) === 'postgres' && node.parameters.operation && node.parameters.operation !== 'executeQuery')
      throw new Error('PostgreSQL 节点只支持 executeQuery。');
  });
  doc.settings ??= {};
  if (!object(doc.settings)) throw new Error('工作流设置必须是对象。');
  const byName = new Map(doc.nodes.map(n=>[n.name,n]));
  for (const [source,ports] of Object.entries(doc.connections)) {
    const sourceNode=byName.get(source);
    const count=sourceNode?outputLabels(sourceNode).length:0;
    if (!count || !object(ports) || !Array.isArray(ports.main ?? []) || (ports.main?.length??0)>count || Object.keys(ports).some(k=>k!=='main'))
      throw new Error('来源节点或输出端口无效。');
    for (const list of ports.main || []) {
      if (list==null) continue;
      if (!Array.isArray(list)) throw new Error('无效的连线列表。');
      for (const edge of list) {
        const target = byName.get(edge?.node);
        if (!target || edge.type !== 'main') throw new Error('无效的目标节点或输入端口。');
        // merge 的输入端口可以到 1..9，其余节点只有一个输入 0。
        const input = Number(edge.index ?? 0);
        if (!Number.isInteger(input) || input < 0 || input >= portCount(target,'inputs'))
          throw new Error('无效的目标节点或输入端口。');
      }
    }
  }
  return doc;
}
function payload(doc) {
  const {name,nodes,connections,settings,staticData,pinData,description,nodeGroups,meta} = doc;
  return {name,nodes,connections,settings,staticData,pinData,description,nodeGroups,meta};
}
function download(filename, doc) {
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([pretty(doc)],{type:'application/json'}));
  a.download = filename+'.json';
  a.click();
  setTimeout(()=>URL.revokeObjectURL(a.href),5000);
}
function replaceEditor(doc, modified = false) {
  const apply = () => {
    wf = doc;
    dirty = modified;
    selected = wf.nodes.length ? wf.nodes.length-1 : -1;
    navigate('editor');
  };
  if (dirty) confirmAction('替换当前工作流','未保存的修改会丢失。是否继续？','继续',apply);
  else apply();
}
const IMPORT_MAX_FILE_SIZE = 2 * 1024 * 1024;

function importPreviewCard(item, checked) {
  const workflow = item.workflow || {};
  const name = typeof workflow.name === 'string' && workflow.name.trim()
    ? workflow.name.trim()
    : `未命名工作流 ${item.index + 1}`;

  const count = Array.isArray(workflow.nodes)
    ? workflow.nodes.length
    : Number.isFinite(item.nodeCount)
      ? item.nodeCount
      : null;

  const blocked = item.errors.length > 0;

  const badge = blocked
    ? '<span style="display:inline-flex;align-items:center;padding:2px 8px;border-radius:999px;font-size:12px;color:#b91c1c;background:#fee2e2;border:1px solid #fecaca;">不可导入</span>'
    : '<span style="display:inline-flex;align-items:center;padding:2px 8px;border-radius:999px;font-size:12px;color:#166534;background:#dcfce7;border:1px solid #bbf7d0;">可导入</span>';

  const renderMessages = (messages, color, background, title) => {
    if (!messages.length) return '';
    return `<div style="margin-top:8px;padding:8px 10px;border-radius:8px;background:${background};">
      <div style="font-weight:600;color:${color};">${title}</div>
      <ul style="margin:4px 0 0;padding-left:18px;color:${color};">
        ${messages.map(message => `<li style="overflow-wrap:anywhere;">${esc(message)}</li>`).join('')}
      </ul>
    </div>`;
  };

  return `<label style="display:block;margin:10px 0;padding:12px;border:1px solid ${blocked ? '#fecaca' : '#d7dce3'};border-radius:10px;background:${blocked ? '#fff7f7' : '#fff'};cursor:${blocked ? 'not-allowed' : 'pointer'};opacity:${blocked ? 0.78 : 1};">
    <div style="display:flex;gap:10px;align-items:flex-start;">
      <input
        type="radio"
        name="selected"
        value="${item.index}"
        ${blocked ? 'disabled' : ''}
        ${checked ? 'checked' : ''}
        style="margin-top:4px;"
      >
      <div style="min-width:0;flex:1;">
        <div style="display:flex;flex-wrap:wrap;gap:8px;align-items:center;">
          <strong style="overflow-wrap:anywhere;">${esc(name)}</strong>
          <span class="muted">${count == null ? '节点数量未知' : `${count} 个节点`}</span>
          ${badge}
        </div>
        ${renderMessages(item.errors, '#b91c1c', '#fef2f2', '错误')}
        ${renderMessages(item.warnings, '#92400e', '#fffbeb', '警告')}
      </div>
    </div>
  </label>`;
}

function openImportPreview(items) {
  const validItems = items.filter(item => item.errors.length === 0);
  const autoSelectOnly = validItems.length === 1;

  const content = `
    <p class="muted" style="margin:0;">
      共解析到 ${items.length} 条工作流，其中 ${validItems.length} 条可导入。请选择一条导入为新草稿。
    </p>
    <div style="margin:12px 0;padding:10px 12px;border-radius:8px;background:#eff6ff;border:1px solid #bfdbfe;color:#1e40af;">
      外部凭据引用会被移除。请在导入后重新选择数据库凭据。
    </div>
    <div style="max-height:52vh;overflow:auto;padding-right:4px;">
      ${items.map(item => importPreviewCard(item, autoSelectOnly && item.errors.length === 0)).join('')}
    </div>
    ${validItems.length ? `
      <p class="muted" style="margin:12px 0 0;">
        导入只会替换当前编辑器内容并标记为未保存草稿，不会覆盖已保存工作流，也不会自动保存或发布。
      </p>
    ` : ''}
  `;

  dialog(
    '工作流导入预览',
    content,
    validItems.length ? '导入为草稿' : null,
    async form => {
      if (!validItems.length) return;

      const index = Number(form.selected);
      const selected = items.find(item => item.index === index && item.errors.length === 0);

      if (!selected) {
        throw new Error('请选择一条没有错误的工作流。');
      }

      const doc = JSON.parse(JSON.stringify(selected.workflow || {}));

      if (!Array.isArray(doc.nodes)) {
        throw new Error('所选工作流缺少节点数据，请重新选择文件。');
      }

      for (const node of doc.nodes) {
        if (node && typeof node === 'object' && Object.prototype.hasOwnProperty.call(node, 'credentials')) {
          delete node.credentials;
        }
      }

      const normalized = normalize(doc);
      replaceEditor(payload(normalized), true);
    },
    true
  );
}

$('#json-file').onchange = async event => {
  const file = event.target.files?.[0];
  event.target.value = '';

  if (!file) return;

  try {
    if (file.size > IMPORT_MAX_FILE_SIZE) {
      throw new Error('JSON 文件不能超过 2 MB，请精简后重新选择。');
    }

    const text = await file.text();
    const jsonText = text.charCodeAt(0) === 0xFEFF ? text.slice(1) : text;

    let parsed;
    try {
      parsed = JSON.parse(jsonText);
    } catch (error) {
      throw new Error(`JSON 解析失败，请确认文件是有效的 n8n 工作流导出文件后重新选择。${error?.message ? `（${error.message}）` : ''}`);
    }

    if (!key) return login(() => previewImport(parsed));
    await previewImport(parsed);
  } catch(error){ report(error); }
};
async function previewImport(parsed){
  try {
    const result = await api('/workflows/import/preview', 'POST', parsed);

    if (result && typeof result === 'object' && result.success === false) {
      throw new Error(result.message || result.error || '导入预览失败，请检查文件后重新选择。');
    }

    const items = (result.data || []).map((item,index) => ({...item,index}));

    if (!items.length) {
      throw new Error('预览结果中没有可导入的工作流，请重新选择文件。');
    }

    openImportPreview(items);
  } catch (error) {
    report(error);
  }
};
let saving = false;
async function save() {
  if (saving) throw new Error('正在保存，请稍候。');
  const missing = wf.nodes.find(n=>!n.disabled && credentialKind(n,nodes[kind(n)]) && !n.credentials?.[credentialKind(n,nodes[kind(n)])]);
  if (missing) {
    select(wf.nodes.indexOf(missing));
    throw new Error('请先为「'+missing.name+'」选择或新建凭据。');
  }
  if (!wf.nodes.length) throw new Error('请先添加一个节点。');
  const current = wf;
  const body = payload(wf);
  const before = JSON.stringify(body);
  saving = true;
  try {
    const created = !current.id;
    const result = await api(created ? '/workflows' : '/workflows/'+encode(current.id)+'?publishIfActive=false',created ? 'POST' : 'PUT',body);
    if (current !== wf) throw new Error('已切换工作流，请在列表查看保存结果。');
    if (JSON.stringify(payload(wf)) !== before) {
      Object.assign(wf,{id:result.id,versionId:result.versionId,active:result.active,activeVersionId:result.activeVersionId});
      throw new Error('保存期间有新的编辑，请再次保存。');
    }
    wf = normalize(result);
    dirty = false;
    if (page === 'editor') editorBar();
  } finally { saving = false; }
}
async function ensureSaved() {
  if (!wf.id || dirty) await save();
}
function publish() {
  dialog('发布工作流','<p>保存并发布当前版本。此操作会替换现有发布版本，启用其中的定时触发器和 Webhook。</p>','发布',async()=>{
    await ensureSaved();
    const result = await api('/workflows/'+encode(wf.id)+'/activate','POST',{versionId:wf.versionId});
    wf = normalize(result);
    editorBar();
    toast('工作流已发布');
  });
}
function deactivate() {
  confirmAction('停用工作流','将停用已发布的定时触发器和 Webhook。未保存的更改仍保留在编辑器中。','停用',async()=>{
    await api('/workflows/'+encode(wf.id)+'/deactivate','POST');
    wf.active = false;
    wf.activeVersionId = null;
    editorBar();
    toast('已停用');
  });
}
function execute() {
  const incoming = new Set(wf.nodes.flatMap(n=>edges(n.name).map(e=>e.node)));
  const roots = wf.nodes.filter(n=>!incoming.has(n.name) && !n.disabled).map(n=>[n.name,n.name]);
  if (!roots.length) throw new Error('请先添加并启用一个起始节点。');
  dialog('执行工作流', `
    <label>起始节点<select name="startNode">${options(roots,wf.nodes.find(n=>kind(n)==='manualTrigger')?.name)}</select></label>
    <label>输入 JSON<textarea name="input" rows="6" required spellcheck="false">{}</textarea></label>
    <small>输入对象或对象数组。执行前会保存当前草稿，已发布版本保持不变。写入操作会修改真实数据库。</small>`,
    '保存并执行', async form=>{
      const input = JSON.parse(form.input);
      await ensureSaved();
      const run = await api('/workflows/'+encode(wf.id)+'/run','POST',{input,startNode:form.startNode});
      await execution(run.executionId);
    });
}

const states = {new:'排队中',running:'执行中',waiting:'等待中',success:'成功',error:'失败',failed:'失败',crashed:'异常中断',canceled:'已停止'};
const stateTag = s => `<span class="pill ${esc(s)}">${esc(Object.hasOwn(states,s)?states[s]:s)}</span>`;
const pending = s => ['new','running','waiting'].includes(s);
function renderOutput() {
  const runs = lastRun.data?.resultData?.runData || {};
  const records = Object.entries(runs).flatMap(([name,entries]) =>
    entries.map((record,index) => ({name,index,record}))).sort((a,b)=>a.record.executionIndex-b.record.executionIndex);
  const output = $('#output');
  if (!output || !records.length) return;
  const choices = records.map(({name,index,record},i) =>
    [i, name+(index?' · 第 '+(index+1)+' 次':'')+' · '+record.executionTime+' ms']);
  output.innerHTML = `<label>节点结果<select id="output-node">${options(choices,choices.length-1)}</select></label>
    <div class="result"><pre></pre></div>`;
  const update = () => {
    const {record} = records[Number($('#output-node').value)];
    const ports=record.data?.main?.map(rows=>rows.map(r=>r.json)) || [];
    const data = record.error || (ports.length>1 ? ports : ports[0] || []);
    const formatted = pretty(data);
    $('#output pre').textContent = formatted.slice(0,150000)+(formatted.length>150000 ? '\n… 下载执行记录以查看完整数据。' : '');
  };
  $('#output-node').onchange = update;
  update();
}
async function execution(id) {
  dialog('执行 #'+id, '<div id="execution-view" class="stack">正在读取执行结果…</div>',null,null,true);
  const view = $('#execution-view');
  const poll = async () => {
    try {
      const run = await api('/executions/'+encode(id)+'?includeData=true');
      if (!modal.open || !view.isConnected) return;
      lastRun = run;
      const error = run.data?.resultData?.error;
      view.innerHTML = `
        <div class="split wrap">
          <div class="row grow">${stateTag(run.status)}<b class="clip">${esc(run.workflowName || run.workflowId)}</b></div>
          <div class="row">
            ${pending(run.status) ? btn('stop','停止','stop') : ''}
            ${['error','crashed','canceled'].includes(run.status) ? btn('retry','重试','refresh') : ''}
            ${btn('result-json','下载 JSON','download')}
          </div>
        </div>
        <small>开始于 ${shortDate(run.startedAt)}　·　Worker ${esc(run.workerId || '—')}　·　模式 ${esc(run.mode)}</small>
        ${error ? `<div class="alert error">${esc(error.message || pretty(error))}</div>` : ''}
        ${pending(run.status) ? '<p class="muted">正在等待执行结果，关闭窗口不会停止任务。</p>' : ''}
        <div id="output" class="stack"></div>`;
      renderOutput();
      if (pending(run.status)) runTimer = setTimeout(poll,1200);
      else if (page === 'executions') loadPage().catch(report);
    } catch (err) {
      if (modal.open && view.isConnected) {
        view.textContent = '执行已提交，请在执行记录中查看结果。';
        report(err);
      }
    }
  };
  await poll();
}
function table(head, rows) {
  return `<div class="card"><table><thead><tr>${head.map(title=>'<th>'+title+'</th>').join('')}</tr></thead>
    <tbody>${rows.map(row=>'<tr>'+row.map(v=>'<td>'+v+'</td>').join('')+'</tr>').join('')}</tbody></table></div>`;
}
function empty(title, note, action='') {
  return `<div class="card empty">${icon(page)}<h2>${title}</h2><p class="muted">${note}</p>${action}</div>`;
}
function listing(rows) {
  switch(page) {
    case 'workflows': return rows.length ? table(['工作流名称','状态','节点数','更新时间',''],rows.map(w=>{
      const id = 'data-id="'+esc(w.id)+'"';
      return [w.isArchived ? '<span class="clip">'+esc(w.name)+'</span>' : btn('open',esc(w.name),'','link clip',id),
        badge(w),w.nodes?.length ?? '—',shortDate(w.updatedAt),
        (w.isArchived ? btn('restore','取消归档','','',id) : '')+btn('history','执行记录','executions','ghost',id)+tool('delete-workflow','删除工作流','delete',id)];
    })) : empty('暂无工作流','添加一个触发器，将数据传递到 PostgreSQL 节点。',btn('new','新建工作流','add','dark'));
    case 'credentials': return rows.length ? table(['凭据名称','类型','ID','更新时间',''],rows.map(c=>{
      const id = 'data-id="'+esc(c.id)+'"';
      return ['<strong class="clip">'+esc(c.name)+'</strong>','PostgreSQL','<code>'+esc(c.id)+'</code>',shortDate(c.updatedAt),
        btn('test','测试连接','','',id)+tool('delete-credential','删除凭据','delete',id)];
    })) : empty('暂无凭据','将数据库连接信息保存为凭据，在多个工作流中复用。',btn('credential','新建凭据','add','dark'));
    case 'executions': return rows.length ? table(['执行 ID','工作流','状态','模式','开始时间','Worker',''],rows.map(run=>{
      const id = 'data-id="'+esc(run.id)+'"';
      return [btn('details','#'+esc(run.id),'','link',id),'<span class="clip">'+esc(run.workflowName || run.workflowId)+'</span>',
        stateTag(run.status),esc(run.mode),shortDate(run.startedAt),esc(run.workerId || '—'),btn('details','查看结果','','',id)];
    })) : empty('暂无执行记录','执行工作流后，可在这里查看各节点的状态和输出。');
  }
}
function cluster({workers, queue, redis,mode}) {
  const runners = workers.flatMap(w=>(w.runners||[]).map(r=>({...r, worker:w.id})));
  const total = field => runners.reduce((sum,r)=>sum + r[field], 0);
  const metrics = [['在线 Worker',workers.length],['在线 Runner',runners.length],['任务槽位 · 忙碌 / 总数',total('busy')+' / '+total('slots')],
                   ['排队中',queue.new],['执行中',queue.running],['等待投递到 Redis',queue.outbox]];
  if(mode==='regular')metrics.pop();
  const workerRows = workers.map(w=>[esc(w.id),esc(w.concurrency),esc(w.runners?.length || 0),shortDate(w.lastSeenAt)]);
  const runnerRows = runners.map(r=>[esc(r.id),esc(r.worker),esc(r.busy+' / '+r.slots),
    (r.capabilities || []).map(k=>'<code class="cap">'+esc(k)+'</code>').join(' ')]);
  return `<div class="split"><h2>集群概览</h2><small>每 5 秒自动刷新</small></div>
    <div class="metrics">${metrics.map(([name,n])=>'<div class="card"><span class="muted">'+name+'</span><strong>'+esc(n)+'</strong></div>').join('')}</div>
    ${mode==='regular'? '<div class="card">单机模式 · PostgreSQL 本地调度</div>':`<div class="card redis-detail"><div class="split"><h2>Redis Streams</h2>
      ${redis.online ? '<span class="redis-up">● 在线</span>' : '<strong class="error">连接中断</strong>'}</div>
      ${redis.online ? `<p class="muted">消息总数 ${esc(redis.length)}　·　已领取待确认 ${esc(redis.pending)}　·　消费组 ${esc(redis.group)}</p><code>${esc(redis.stream)}</code>` :
        '<p>新任务会保存在数据库中，连接恢复后自动投递。</p>'}</div>`}
    <h2>Worker</h2>
    ${workerRows.length ? table(['实例 ID','最大并发','已连接 Runner','最近心跳'],workerRows) :
    empty('没有在线 Worker','已提交的任务将在队列中等待 Worker 上线。')}
    <h2>Task Runner</h2>
    ${runnerRows.length ? table(['实例 ID','所属 Worker','忙碌 / 总槽位','任务类型'],runnerRows) :
    empty('没有在线 Runner','Code 需要外部 Runner，其他节点仍可执行。')}`;
}
async function loadPage() {
  if (page === 'editor' || !key) return;
  const request = ++requestNumber;
  const q = new URLSearchParams({limit:'25'});
  if (page === 'workflows') { q.set('sortBy','updatedAt'); q.set('sortOrder','desc'); }
  if (cursorHistory.at(-1)) q.set('cursor',cursorHistory.at(-1));
  if (filterId) q.set('workflowId',filterId);
  const res = await api('/'+page+(page === 'cluster' ? '' : '?'+q.toString()));
  if (request !== requestNumber || page === 'editor' || !key) return;
  nextCursor = res.nextCursor;
  const filter = filterId ? `<div class="row"><b class="clip">工作流 ${esc(filterId)}</b>${btn('all','清除筛选','close','ghost')}</div>` : '';
  const pager = cursorHistory.length > 1 || nextCursor ?
    `<div class="split"><small>第 ${cursorHistory.length} 页</small><div class="row">
      ${btn('previous','上一页','','',cursorHistory.length>1 ? '' : 'disabled')}
      ${btn('next','下一页','','',nextCursor ? '' : 'disabled')}</div></div>` : '';
  $('.page-content').innerHTML = page === 'cluster' ? cluster(res) : filter+listing(res.data)+pager;
}
function navigate(destination, workflowId='') {
  drag = linking = null;
  clearInterval(pageTimer);
  requestNumber++;
  page = destination;
  cursorHistory = [''];
  filterId = workflowId;
  document.title = 'RustFlow · '+labels[page];
  $('#nav').innerHTML = Object.entries(labels).map(([id,label])=>
    btn('nav',label,id,'','data-page="'+id+'"'+(id === page ? ' aria-current="page"' : ''))).join('');
  if (page === 'editor') {
    renderEditor();
    if (key) loadCredentials().then(()=>{
      if (page === 'editor' && $('#pg-credential') && !$('#inspector').contains(document.activeElement)) inspector();
    }).catch(report);
    return;
  }
  const actions = {
    workflows: btn('import','导入 JSON','upload') + btn('new','新建工作流','add','primary'),
    credentials: btn('credential','MySQL 凭据','add','','data-type="mySql"')+btn('credential','PostgreSQL 凭据','add','primary')
  };
  $('#toolbar').innerHTML = `<h1>${labels[page]}</h1><div class="actions row">${btn('refresh','刷新','refresh','ghost')}${actions[page] || ''}</div>`;
  workspace.innerHTML = '<div class="page"><div class="page-content stack"><p class="muted">加载中…</p></div></div>';
  loadPage().catch(err=>{
    if ($('.page-content')) $('.page-content').textContent = '读取失败，请连接 Master 后刷新。';
    report(err);
  });
  if (page === 'cluster') pageTimer = setInterval(()=>loadPage().catch(report),5000);
}

const actions = {
  nav: ({page}) => navigate(page),
  login: () => login(),
  disconnect: () => confirmAction('断开连接','清除此标签页的密钥和编辑内容，包括所有未保存的修改。','断开连接',()=>{
    sessionStorage.removeItem(keyName);
    dirty = false;
    location.reload();
  }),
  close: () => modal.close(),
  new: () => replaceEditor(blank()),
  restore: async ({id}) => {
    await api('/workflows/'+encode(id)+'/unarchive','POST');
    await loadPage();
  },
  open: async ({id}) => {
    if (wf.id === id && dirty) return navigate('editor');
    replaceEditor(normalize(await api('/workflows/'+encode(id))));
  },
  import: () => $('#json-file').click(),
  export: () => download(wf.name,payload(wf)),
  rename: () => dialog('工作流名称',`<label>名称<input autofocus required name="name" value="${esc(wf.name)}" maxlength="128"></label>`,'确定',({name})=>{
    if (!name.trim()) throw new Error('名称不能为空。');
    wf.name = name.trim();
    markDirty();
    editorBar();
  }),
  'delete-workflow': ({id}) => confirmAction('删除工作流','将删除工作流 '+id+' 及其版本。此操作不可撤销。','删除',async()=>{
    await api('/workflows/'+encode(id),'DELETE');
    if (wf.id === id) { wf = blank(); selected = 0; dirty = false; }
    await loadPage();
  }),
  save: async () => { await save(); toast(wf.active?'已保存草稿，重新发布后生效。':'已保存草稿'); },
  run: execute, publish, deactivate,
  add: addMenu, insert: ({type})=>insert(type), hide: ()=>select(-1),
  'delete-node': removeNode,
  'add-row': ({path})=>changeRows(path),
  'remove-row': ({path,row})=>changeRows(path,row),
  unlink: ({edge})=>{
    const [a,b,port,inPort]=edge.split(' ').map(Number);
    const source=wf.nodes[a].name,target=wf.nodes[b].name;
    const many=portCount(wf.nodes[b],'inputs')>1;
    confirmAction('移除连接',source+' → '+target+(many?`（输入 ${inPort+1}）`:''),'移除',()=>{
      setEdges(source,outputs(source)[port]
        .filter(e=>!(e.node === target && Number(e.index ?? 0) === inPort)),port);
      markDirty();
      drawEdges();
    });
  },
  fit, 'zoom-in': ()=>changeZoom(1.2), 'zoom-out': ()=>changeZoom(1/1.2),
  credential: showCredential,
  test: async ({id})=>{
    const result = await api('/credentials/'+encode(id)+'/test','POST');
    if (result.status !== 'OK') throw new Error(result.message || '连接失败');
    toast('连接成功');
  },
  'delete-credential': ({id})=>confirmAction('删除凭据','删除凭据 '+id+' 会导致引用它的工作流执行失败。','删除',async()=>{
    await api('/credentials/'+encode(id),'DELETE');
    await loadPage();
  }),
  next: async ()=> { if (nextCursor) { cursorHistory.push(nextCursor); await loadPage(); } },
  previous: async ()=> { if (cursorHistory.length > 1) { cursorHistory.pop(); await loadPage(); } },
  refresh: loadPage,
  history: ({id})=> {
    if (!id && !wf.id) throw new Error('请先保存工作流。');
    navigate('executions',id || wf.id);
  },
  all: ()=>navigate('executions'),
  details: ({id})=>execution(id),
  'result-json': ()=>download('execution-'+lastRun.id,lastRun),
  stop: ()=>confirmAction('停止执行','已提交到数据库的写入不会撤销。','停止',async()=>{
    const id = lastRun.id;
    await api('/executions/'+encode(id)+'/stop','POST');
    await execution(id);
  }),
  retry: ()=>dialog('重试执行','<p>重试将再次运行工作流，可能重复写入。请确认写操作具有幂等性。</p>','重试',async()=>{
    const run = await api('/executions/'+encode(lastRun.id)+'/retry','POST',{});
    await execution(run.id || run.executionId);
  })
};
const online = new Set(['save','publish','deactivate','run','credential','history','refresh']);
document.addEventListener('click',async e=>{
  const el = e.target.closest('[data-action]');
  if (!el || el.disabled) return;
  if (linking) { linking = null; drawEdges(); }
  const {action,page:dest} = el.dataset;
  const perform = () => actions[action](el.dataset);
  if (!key && (online.has(action) || (action === 'nav' && dest !== 'editor'))) return login(perform);
  try {
    if (el instanceof HTMLButtonElement) el.disabled = true;
    await perform();
  } catch (err) { report(err); }
  finally { if (el instanceof HTMLButtonElement) el.disabled = false; }
});
document.addEventListener('keydown', e=>{
  if (modal.open || page !== 'editor') return;
  if (e.key === 'Escape') {
    linking = drag = null;
    drawEdges();
    return;
  }
  if ((e.ctrlKey || e.metaKey) && (e.key.toLowerCase()==='s' || e.key==='Enter')) {
    e.preventDefault();
    if (e.target.dataset.field === 'name') e.target.blur();
    $(e.key==='Enter' ? '[data-action=run]' : '[data-action=save]').click();
  }
  if (e.target.matches('input,textarea,select,button')) return;
  if (e.key === 'Delete' && selected >= 0) removeNode();
  if (e.key === 'Enter' && e.target.matches('.node')) select(Number(e.target.dataset.index));
  if (e.key === 'Enter' && e.target.matches('.edge')) actions.unlink(e.target.dataset);
});
window.addEventListener('beforeunload', e=> { if (dirty) { e.preventDefault(); e.returnValue = ''; } });
window.addEventListener('resize', ()=> { if (page === 'editor') fit(); });
async function bootstrap() {
  const response = key ? await fetch('/api/v1/node-types',{headers:{'X-N8N-API-KEY':key}}) : await fetch('/node-types.json');
  if(response.status===401 && key){key='';sessionStorage.removeItem(keyName);page='editor';return bootstrap();}
  if (!response.ok) throw new Error('节点目录加载失败。');
  for (const spec of (await response.json()).data) nodes[kind(spec)] = spec;
  wf = blank(true);
  sessionBar();
  navigate(page);
}
bootstrap().catch(e=>{workspace.textContent='无法加载节点，请刷新页面。'+e.message;});
