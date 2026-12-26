import { chromium as playwright } from 'playwright-core';
import chromium from '@sparticuz/chromium';
import assert from 'node:assert/strict';

const url = process.env.RF_URL;
const token = process.env.N8N_API_KEY;
if (!url || !token) throw Error('Set RF_URL and N8N_API_KEY');

const ORIGINAL_NAME = '保留原草稿-不覆盖';
const IMPORT_NAME = '旧版 Set 安全迁移';
const XSS_NODE = '恶意节点 <img src="x" onerror="window.__xss=true"><b data-rf-xss>XSS</b>';
const XSS_WORKFLOW = '不兼容流程 <img src="x" onerror="window.__xss=true"><b data-rf-xss>BAD</b>';

const browser = await playwright.launch({
  executablePath: await chromium.executablePath(),
  args: chromium.args
});
const page = await browser.newPage({ viewport: { width: 1440, height: 928 } });
const errors = [];
let nativeDialog = '';

page.setDefaultTimeout(12000);
page.on('pageerror', e => errors.push(e.message));
page.on('dialog', async d => {
  nativeDialog = d.message();
  await d.accept().catch(() => {});
});
await page.addInitScript(() => {
  window.__xss = false;
});

const click = selector => page.locator(selector).first().click();
const shot = name => process.env.RF_SHOTS && page.screenshot({ path: `${process.env.RF_SHOTS}/${name}.png` });

const addNode = async (type, port) => {
  await click('[data-action=add]');
  if (port !== undefined) await page.locator('#from-port').selectOption(String(port));
  await click(`[data-type="${type}"]`);
};

const gotoWorkflows = async () => {
  await click('[data-page=workflows]');
  await page.locator('[data-action=new]').waitFor();
};

const renameWorkflow = async name => {
  await click('[data-action=rename]');
  await page.fill('dialog input[name=name]', name);
  await click('dialog button[type=submit]');
};

const saveDraft = async () => {
  await click('[data-action=save]');
  await page.getByText('已保存草稿', { exact: true }).first().waitFor();
};

const openImportInput = async () => {
  let input = page.locator('#json-file');
  if (await input.count() === 0) {
    const importButton = page.locator('[data-action=import], button:has-text("导入")').first();
    if (await importButton.isVisible().catch(() => false)) {
      await importButton.click();
    } else {
      await gotoWorkflows();
    }
  }
  await page.locator('#json-file').waitFor({ state: 'attached' });
};

const chooseImport = async (buffer, selectedIndex) => {
  await page.locator('#json-file').setInputFiles({
    name: 'workflows.json',
    mimeType: 'application/json',
    buffer
  });

  const dialog = page.locator('dialog').filter({
    has: page.locator('input[name=selected]')
  }).last();
  await dialog.waitFor();

  const radios = dialog.locator('input[name=selected]');
  await radios.nth(0).waitFor();

  if(selectedIndex!==0) assert.equal(await radios.nth(0).isDisabled(), true, '不兼容流程的单选项应禁用');
  assert.equal(await radios.nth(selectedIndex).isDisabled(), false, '兼容流程应可选择');

  const previewText = await dialog.textContent();
  if(selectedIndex!==0) assert.ok(previewText.includes('<b data-rf-xss>'), '恶意显示名应按文本转义展示');
  assert.equal(await page.evaluate(() => window.__xss), false, '恶意节点名不应作为 HTML 执行');
  assert.equal(await page.locator('[data-rf-xss]').count(), 0, '不应注入恶意 HTML 元素');

  if(selectedIndex) await shot('preview');
  await radios.nth(selectedIndex).check({ force: true });
  await dialog.locator('button[type=submit]').click();
  await dialog.waitFor({ state: 'hidden' }).catch(() => {});
};

const legacyWorkflow = {
  name: IMPORT_NAME,
  nodes: [
    {
      id: 'set-old-v1',
      name: XSS_NODE,
      type: 'n8n-nodes-base.set',
      typeVersion: 1,
      position: [0, 0],
      parameters: {
        mode: 'manual',
        duplicateItem: false,
        include: 'all',
        values: {
          string: [
            {
              name: 'greeting',
              value: '=hello {{ $json.name }}'
            }
          ]
        }
      }
    },
    {
      id: 'noop-after-set',
      name: '收尾节点',
      type: 'n8n-nodes-base.noOp',
      typeVersion: 1,
      position: [260, 0],
      parameters: {}
    }
  ],
  connections: {
    [XSS_NODE]: {
      main: [[
        {
          node: '收尾节点',
          type: 'main',
          index: 0
        }
      ]]
    }
  },
  settings: {},
  active: false
};

const unsupportedWorkflow = {
  name: XSS_WORKFLOW,
  nodes: [
    {
      id: 'unknown-node',
      name: '未知节点',
      type: 'n8n-nodes-base.__rustflow_unsupported__',
      typeVersion: 1,
      position: [0, 0],
      parameters: {}
    }
  ],
  connections: {},
  settings: {},
  active: false
};

const simpleWorkflow = {
  name: '未保存确认后导入',
  nodes: [
    {
      id: 'simple-noop',
      name: '简单节点',
      type: 'n8n-nodes-base.noOp',
      typeVersion: 1,
      position: [0, 0],
      parameters: {}
    }
  ],
  connections: {},
  settings: {},
  active: false
};

try {
  await page.addInitScript(key => {
    sessionStorage.setItem('rustflow.sessionKey', key);
  }, token);

  await page.goto(url);
  await gotoWorkflows();

  await click('[data-action=new]');
  await renameWorkflow(ORIGINAL_NAME);
  await saveDraft();
  await gotoWorkflows();
  await shot('before-import');

  const cliArray = [unsupportedWorkflow, legacyWorkflow];
  const bomJson = `\uFEFF${JSON.stringify(cliArray)}`;
  await openImportInput();
  await chooseImport(Buffer.from(bomJson, 'utf8'), 1);

  await page.locator('[data-action=run]').waitFor();
  await page.locator('.node').first().waitFor();
  assert.equal(await page.evaluate(() => window.__xss), false);
  assert.equal(await page.locator('[data-rf-xss]').count(), 0);
  await shot('imported-legacy-set');

  await click('[data-index="0"]');
  const fieldName = page.locator('[aria-label="字段名"]').first();
  const fieldValue = page.locator('[aria-label="字段值"]').first();
  await fieldName.waitFor();
  assert.equal(await fieldName.inputValue(), 'greeting');
  assert.match(await fieldValue.inputValue(), /hello[\s\S]*\$json\.name/);

  await saveDraft();

  await click('[data-action=run]');
  await page.fill(
    'textarea[name=input]',
    JSON.stringify([{ name: '小明' }])
  );
  await click('dialog button[type=submit]');
  await page.locator('#execution-view .success').waitFor();

  const output = await page.locator('#output pre').textContent();
  assert.match(output, /hello\s*小明/);
  await shot('imported-run-result');

  await click('[data-action=close]').catch(() => {});
  await gotoWorkflows();

  await page.getByText(ORIGINAL_NAME, { exact: true }).first().waitFor();
  await page.getByText(IMPORT_NAME, { exact: true }).first().waitFor();

  await page.getByText(ORIGINAL_NAME, { exact: true }).first().click();
  await page.locator('[data-index="0"]').waitFor();
  assert.equal(await page.locator('.node').count(), 1, '原草稿不应被导入覆盖');

  await addNode('noOp');
  assert.equal(await page.locator('.node').count(), 2);

  nativeDialog = '';
  const secondBuffer = Buffer.from(JSON.stringify(simpleWorkflow), 'utf8');
  await openImportInput();
  await chooseImport(secondBuffer, 0);

  let confirmedUnsaved = Boolean(nativeDialog);
  const leaveDialog = page.locator('dialog').filter({
    hasText: /未保存|放弃|不保存|离开|继续导入|确认导入/
  }).last();

  try {
    await leaveDialog.waitFor({ state: 'visible', timeout: 3000 });
    await leaveDialog
      .locator('button[type=submit]')
      .last()
      .click();
    confirmedUnsaved = true;
  } catch {}

  await page.locator('[data-action=run]').waitFor();
  assert.ok(confirmedUnsaved, '存在未保存草稿时，导入前应弹出确认');

  assert.deepEqual(errors, []);
  console.log('BOM、CLI 数组、不兼容节点禁用、显示名转义、Set.values v1/$json 迁移、保存运行及草稿保留均验证通过');
} catch (e) {
  await shot('import-failure');
  console.log(errors, await page.locator('body').innerText().catch(() => ''));
  throw e;
} finally {
  await browser.close();
}
