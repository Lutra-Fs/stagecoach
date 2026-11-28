(function (dispatch, log, finish, source, names) {
    'use strict';
    const stringify = JSON.stringify;
    const parse = JSON.parse;
    const create = Object.create;
    const freeze = Object.freeze;
    const define = Object.defineProperty;
    const getProto = Object.getPrototypeOf;
    const ErrorType = Error;
    const functionText = Function.prototype.toString;
    const apply = Reflect.apply;
    const AsyncFunction = getProto(async function () {}).constructor;
    const encode = value => {
        const text = stringify(value);
        if (text === undefined) throw new ErrorType('Value is not JSON serialisable');
        return text;
    };
    const hardenFunction = fn => {
        Object.setPrototypeOf(fn, null);
        return freeze(fn);
    };
    const script = new AsyncFunction('"use strict";\n' + source);
    const expected = 'async function anonymous(\n) {\n"use strict";\n' + source + '\n}';
    if (apply(functionText, script, []) !== expected) {
        throw new ErrorType('Source must be a single async function body');
    }

    const root = create(null);
    for (const name of names) {
        const parts = name.split('.');
        let parent = root;
        for (let i = 0; i < parts.length - 1; i++) {
            parent = parent[parts[i]] || (parent[parts[i]] = create(null));
        }
        parent[parts[parts.length - 1]] = hardenFunction(async (...args) => {
            if (args.length > 1) throw new ErrorType('Host functions accept one JSON argument');
            return parse(dispatch(name, encode(args.length === 0 ? null : args[0])));
        });
    }
    const lock = object => {
        for (const key of Object.keys(object)) {
            if (typeof object[key] === 'object') lock(object[key]);
        }
        freeze(object);
    };
    lock(root);
    for (const name of Object.keys(root)) {
        if (name in globalThis) throw new ErrorType('Host name collides with a global: ' + name);
        define(globalThis, name, { value: root[name], enumerable: true });
    }
    const consoleObject = create(null);
    consoleObject.log = hardenFunction((...args) => {
        log(args.map(v => typeof v === 'string' ? v : encode(v)).join(' '));
    });
    define(globalThis, 'console', { value: freeze(consoleObject), enumerable: true });

    return (async () => finish(stringify(await script())))();
})
