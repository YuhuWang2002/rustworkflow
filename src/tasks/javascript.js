(async () => {
    const {items, each, context} = JSON.parse(globalThis.__input);
    delete globalThis.__input;
    const inputRows = items.map(json => ({json}));
    const $workflow = {id: context.workflowId, name: context.workflowName};
    const $execution = {id: context.executionId};
    const console = {log(){}, warn(){}, error(){}, info(){}};
    async function execute($itemIndex) {
        const $input = {all: () => inputRows, first: () => inputRows[0], last: () => inputRows.at(-1), item: inputRows[$itemIndex]};
        const $json = $input.item?.json;
        const $items = () => inputRows;
        /* BODY */
    }
    const outputRows = [];
    if (!each) return JSON.stringify(await execute(0));
    for (let i = 0; i < inputRows.length; ++i) outputRows.push(await execute(i));
    return JSON.stringify(outputRows);
})()
