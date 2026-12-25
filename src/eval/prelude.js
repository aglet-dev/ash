// What a script finds in its global scope. `call` hands an operation to Rust and
// returns a promise, `print` keeps a line for the end.
(call, print) => {
  // Made here, the error has the place in the script that made the call.
  const send = (name, ...args) => call(name, JSON.stringify(args, whole), new Error());
  // Half of an emoji has no form outside of JavaScript.
  const whole = (key, value) => (typeof value === 'string' ? value.toWellFormed() : value);

  globalThis.ash = Object.freeze({
    run: async (command, options) => send('run', command, options),
    ard: async (command, options) => send('ard', command, options),
    aed: async (command, options) => send('aed', command, options),
    start: async (name, command, options) => send('start', name, command, options),
    wait: async (job, options) => send('wait', job, options),
    stop: async (job) => send('stop', job),
    status: async (job) => send('status', job),
    log: async (job, tail) => send('log', job, tail),
    slots: () => call('slots', '[]', new Error()),
  });

  const show = (value) => {
    if (typeof value === 'string') return value;
    if (value instanceof Error) return String(value);
    if (value instanceof Map || value instanceof Set) value = [...value];
    try {
      return JSON.stringify(value) ?? String(value);
    } catch {
      return String(value);
    }
  };
  const log = (...values) => print(values.map(show).join(' ').toWellFormed());
  const nothing = () => {};
  globalThis.console = {
    log, info: log, warn: log, error: log, debug: log, trace: log, dir: log, table: log,
    group: log, groupCollapsed: log, groupEnd: nothing, time: nothing, timeEnd: nothing,
    assert: (condition, ...values) => {
      if (!condition) log('Assertion failed:', ...values);
    },
  };
}
