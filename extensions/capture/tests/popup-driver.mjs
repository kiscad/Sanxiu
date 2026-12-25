import { setTimeout as wait } from 'node:timers/promises';

export async function until(fn, label) {
  for (let n = 0; n < 160; n++) {
    const result = await fn();
    if (result) return result;
    await wait(60);
  }
  throw Error('Timeout · ' + label);
}

// Chrome exposes its toolbar popover as a separate target, not a page tab.
export async function popupSession(control, id, targetId) {
  if (targetId) await control.send('Extensions.triggerAction', { id, targetId });
  const target = await until(
    async () =>
      (await control.send('Target.getTargets')).targetInfos.find(
        (t) => t.url === 'chrome-extension://' + id + '/popup.html',
      ),
    'popup',
  );
  const { sessionId } = await control.send('Target.attachToTarget', { targetId: target.targetId });
  let number = 0;
  async function evaluate(expression) {
    const id = ++number;
    const result = new Promise((resolve, reject) => {
      const fn = (msg) => {
        if (msg.sessionId !== sessionId) return;
        const data = JSON.parse(msg.message);
        if (data.id !== id) return;
        clearTimeout(timeout);
        control.off('Target.receivedMessageFromTarget', fn);
        if (data.result?.exceptionDetails) reject(Error(data.result.exceptionDetails.text));
        else resolve(data.result?.result?.value);
      };
      const timeout = setTimeout(() => reject(Error('Popup timeout')), 3500);
      control.on('Target.receivedMessageFromTarget', fn);
    });
    await control.send('Target.sendMessageToTarget', {
      sessionId,
      message: JSON.stringify({
        id,
        method: 'Runtime.evaluate',
        params: { expression, returnByValue: true, awaitPromise: true },
      }),
    });
    return result;
  }
  async function has(text) {
    let last;
    try {
      await until(async () => {
        last = await evaluate('document.body?.innerText');
        return last?.includes(text);
      }, text);
    } catch (e) {
      throw Error(e.message + ' · ' + last);
    }
  }
  return {
    evaluate,
    has,
    click: (label) =>
      evaluate(
        '[...document.querySelectorAll("button")].find(e=>e.innerText===' +
          JSON.stringify(label) +
          ').click()',
      ),
    close: async () => {
      await control.send('Target.closeTarget', { targetId: target.targetId });
      await until(
        async () =>
          !(await control.send('Target.getTargets')).targetInfos.some((t) => t.targetId === target.targetId),
        'close popup',
      );
    },
  };
}
