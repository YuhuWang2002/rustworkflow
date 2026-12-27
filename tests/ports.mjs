// 动态端口回归：一个多输出 Switch + 双输入 Merge 的工作流，后端能建，
// 画布也必须能打开、保存、重开后原样还原，并且能拖到第 2 个输入端口。
// 用法：RF_URL=http://127.0.0.1:<port> N8N_API_KEY=<key> node tests/ports.mjs
import {chromium as playwright} from 'playwright-core';
import chromium from '@sparticuz/chromium';
import assert from 'node:assert/strict';

const url = process.env.RF_URL.replace(/\/$/,''), token = process.env.N8N_API_KEY;
if(!url || !token) throw Error('Set RF_URL and N8N_API_KEY');
const api = (path, init={}) => fetch(url+'/api/v1/'+path,{
  ...init, headers:{'X-N8N-API-KEY':token,'Content-Type':'application/json',...init.headers}})
  .then(async r => { const body = await r.text(); if(!r.ok) throw Error(path+' '+r.status+' '+body.slice(0,200)); return body?JSON.parse(body):{}; });

const edge = (node,index=0) => ({node,type:'main',index});
const rules = [1,2,3].map((v,i) => ({
  conditions:{options:{caseSensitive:true,typeValidation:'strict',version:2},
    conditions:[{id:'r'+i,leftValue:'={{ $json.v }}',operator:{type:'number',operation:'equals'},rightValue:v}],
    combinator:'and'},
  renameOutput:true, outputKey:['one','two','three'][i]
}));
// 一条 Switch 三分支 + Merge 两输入的工作流：只有动态端口才画得出来。
const workflow = {
  name:'动态端口',
  nodes:[
    {name:'Start',type:'n8n-nodes-base.manualTrigger',parameters:{},position:[0,100]},
    {name:'Route',type:'n8n-nodes-base.switch',position:[240,100],
      parameters:{mode:'rules',rules:{values:rules},options:{}}},
    {name:'Left',type:'n8n-nodes-base.noOp',parameters:{},position:[520,20]},
    {name:'Right',type:'n8n-nodes-base.noOp',parameters:{},position:[520,240]},
    {name:'Merge',type:'n8n-nodes-base.merge',position:[800,120],parameters:{mode:'append',numberInputs:2}},
    {name:'After',type:'n8n-nodes-base.noOp',parameters:{},position:[1060,120]}
  ],
  connections:{
    Start:{main:[[edge('Route')]]},
    Route:{main:[[edge('Left')],[],[edge('Right')]]},
    Left:{main:[[edge('Merge',0)]]},
    Merge:{main:[[edge('After')]]}
  },
  settings:{}
};

const created = await api('workflows',{method:'POST',body:JSON.stringify(workflow)});
const browser = await playwright.launch({executablePath:await chromium.executablePath(),args:chromium.args});
const page = await browser.newPage({viewport:{width:1440,height:928}});
page.setDefaultTimeout(8000);
const errors=[]; page.on('pageerror',e=>errors.push(e.message));
const node = name => page.locator(`.node:has-text("${name}")`).first();
const openWorkflow = async () => {
  await page.goto(url);
  await page.addInitScript(key=>sessionStorage.setItem('rustflow.sessionKey',key),token);
  await page.goto(url);
  await page.locator('[data-page=workflows]').click();
  await page.getByText('动态端口',{exact:true}).first().click();
  await page.locator('.edge').first().waitFor();
};
try {
  await openWorkflow();
  // 3 个 Switch 输出、2 个 Merge 输入；连线 5 条
  assert.equal(await node('Route').locator('.pin.out').count(),3);
  assert.equal(await node('Merge').locator('.pin.in').count(),2);
  assert.equal(await page.locator('.edge').count(),5);

  // 从 Switch 第 2 个输出拖到 Merge 的**第 2 个输入端口**
  const out = await node('Route').locator('.pin.out').nth(1).boundingBox();
  const second = await node('Merge').locator('.pin.in').nth(1).boundingBox();
  await page.mouse.move(out.x+out.width/2, out.y+out.height/2);
  await page.mouse.down();
  await page.mouse.move(second.x+second.width/2, second.y+second.height/2, {steps:8});
  await page.mouse.up();
  assert.equal(await page.locator('.edge').count(),6);

  // 保存草稿并重开：端口和连线都要原样回来
  await page.locator('[data-action=save]').click();
  await page.getByText('已保存草稿',{exact:true}).first().waitFor();
  await openWorkflow();
  assert.equal(await node('Route').locator('.pin.out').count(),3);
  assert.equal(await node('Merge').locator('.pin.in').count(),2);
  assert.equal(await page.locator('.edge').count(),6);
  const saved = await api('workflows/'+created.id);
  const intoMerge = Object.values(saved.connections).flatMap(p=>p.main??[])
    .flat().filter(e=>e?.node==='Merge').map(e=>Number(e.index??0)).sort();
  assert.deepEqual(intoMerge,[0,1]);

  // 跑一遍：只有 v=1 满足分支，空分支也要把 Merge/After 带起来
  await page.locator('[data-action=run]').click();
  await page.fill('textarea[name=input]',JSON.stringify([{v:1,id:'A'}]));
  await page.locator('dialog button[type=submit]').click();
  await page.locator('#execution-view .success').waitFor();
  assert.deepEqual(errors,[]);

  // 同一个输出接到同一个 Merge 的**两个**输入端口：画布要能画、保存要能存、
  // 重开要还在。连线的身份是 (源, 输出端口, 目标, 输入端口)，不能只看目标节点，
  // 否则第二条线会被当成 duplicate connection 丢掉。
  await page.locator('[data-action=close]').click();
  await openWorkflow();
  const out2 = await node('Left').locator('.pin.out').first().boundingBox();
  const other = await node('Merge').locator('.pin.in').nth(1).boundingBox();
  await page.mouse.move(out2.x+out2.width/2, out2.y+out2.height/2);
  await page.mouse.down();
  await page.mouse.move(other.x+other.width/2, other.y+other.height/2, {steps:8});
  await page.mouse.up();
  assert.equal(await page.locator('.edge').count(),7);
  await page.locator('[data-action=save]').click();
  await page.getByText('已保存草稿',{exact:true}).first().waitFor();
  const both = await api('workflows/'+created.id);
  const fromLeft = both.connections.Left.main[0]
    .filter(e=>e?.node==='Merge').map(e=>Number(e.index??0)).sort();
  assert.deepEqual(fromLeft,[0,1]);
  await openWorkflow();
  assert.equal(await page.locator('.edge').count(),7);

  console.log('动态端口：3 输出 Switch、2 输入 Merge、拖拽接第 2 个输入端口、同一输出接两个输入端口、保存重开、执行均通过');
} catch (e) {
  console.log(errors,(await page.locator('body').innerText()).slice(-800));
  throw e;
} finally {
  await browser.close();
  await api('workflows/'+created.id,{method:'DELETE'}).catch(()=>{});
}
