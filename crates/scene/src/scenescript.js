// What a scene's scripts see: the part of Wallpaper Engine's SceneScript that
// sets what is on screen. There is no sound, pointer or media player, and no
// timeline animation: those parts answer and do nothing.
'use strict';
(() => {
    const MOST_TIMERS = 1000;

    class Vector {
        constructor(keys, args) {
            const [x, ...rest] = args;
            if (typeof x === 'string') args = x.trim().split(/\s+/).map(Number);
            else if (typeof x === 'object' && x !== null) args = keys.map((k) => x[k]);
            else if (rest.length === 0) args = keys.map(() => x ?? 0);
            keys.forEach((k, i) => { this[k] = args[i] ?? 0; });
        }
        #keys() { return Object.keys(this); }
        #map(other, f) {
            const given = typeof other === 'number';
            return new this.constructor(
                ...this.#keys().map((k) => f(this[k], given ? other : other?.[k] ?? 0)));
        }
        add(o) { return this.#map(o, (a, b) => a + b); }
        subtract(o) { return this.#map(o, (a, b) => a - b); }
        multiply(o) { return this.#map(o, (a, b) => a * b); }
        divide(o) { return this.#map(o, (a, b) => a / b); }
        min(o) { return this.#map(o, Math.min); }
        max(o) { return this.#map(o, Math.max); }
        mix(o, t) { return this.#map(o, (a, b) => a + (b - a) * t); }
        abs() { return this.#map(0, Math.abs); }
        negate() { return this.multiply(-1); }
        copy() { return this.#map(0, (a) => a); }
        dot(o) { return this.#keys().reduce((sum, k) => sum + this[k] * o[k], 0); }
        lengthSqr() { return this.dot(this); }
        length() { return Math.sqrt(this.lengthSqr()); }
        normalize() { return this.divide(this.length() || 1); }
        equals(o) { return this.#keys().every((k) => this[k] === o[k]); }
        toString() { return this.#keys().map((k) => this[k]).join(' '); }
    }
    class Vec2 extends Vector { constructor(...a) { super(['x', 'y'], a); } }
    class Vec3 extends Vector {
        constructor(...a) { super(['x', 'y', 'z'], a); }
        cross(o) {
            return new Vec3(this.y * o.z - this.z * o.y, this.z * o.x - this.x * o.z,
                this.x * o.y - this.y * o.x);
        }
    }
    class Vec4 extends Vector { constructor(...a) { super(['x', 'y', 'z', 'w'], a); } }

    let objects = [];
    let layers = [];
    const scripts = [];
    const constants = [];
    const changed = new Set();
    const changedConstants = new Set();
    const timers = new Map();
    const stored = new Map();
    let errors = [];
    let timer = 0;

    const VECTORS = ['origin', 'scale', 'angles', 'color'];
    const NUMBERS = ['alpha', 'maxwidth', 'pointsize'];
    const WORDS = ['text', 'horizontalalign', 'verticalalign'];

    // Keeps what a script wrote only if it is of the property's kind.
    const write = (index, key, value) => {
        const object = objects[index];
        if (VECTORS.includes(key)) {
            const v = new Vec3(value);
            if (![v.x, v.y, v.z].every(Number.isFinite)) return;
            object[key] = v;
        } else if (NUMBERS.includes(key)) {
            if (!Number.isFinite(Number(value))) return;
            object[key] = Number(value);
        } else if (WORDS.includes(key)) {
            object[key] = String(value).slice(0, 1000);
        } else {
            object[key] = Boolean(value);
        }
        changed.add(index);
    };
    const read = (index, key) => {
        const value = objects[index][key];
        return VECTORS.includes(key) ? value.copy() : value;
    };

    const animation = () => ({
        frameCount: 1, rate: 1, duration: 0,
        play() {}, stop() {}, pause() {}, isPlaying: () => false,
        setFrame() {}, getFrame: () => 0,
    });

    // Column-major 4x4 of an object and its parents.
    const world = (index) => {
        let [a, b, c, d, x, y] = [1, 0, 0, 1, 0, 0];
        for (let i = index, n = 0; i !== null && n <= objects.length; n++) {
            const { origin, scale, angles, parent } = objects[i];
            const turn = angles.z * Math.PI / 180;
            const [cos, sin] = [Math.cos(turn), Math.sin(turn)];
            const [pa, pb, pc, pd] =
                [cos * scale.x, sin * scale.x, -sin * scale.y, cos * scale.y];
            [a, b, c, d, x, y] = [pa * a + pc * b, pb * a + pd * b, pa * c + pc * d,
                pb * c + pd * d, pa * x + pc * y + origin.x, pb * x + pd * y + origin.y];
            i = parent;
        }
        return { m: [a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, x, y, 0, 1] };
    };

    const layer = (index) => {
        if (layers[index]) return layers[index];
        const made = {
            get name() { return objects[index].name; },
            get size() { return new Vec2(...objects[index].size); },
            getParent: () => {
                const { parent } = objects[index];
                return parent === null ? undefined : layer(parent);
            },
            getChildren: () => objects.flatMap((o, i) => (o.parent === index ? [layer(i)] : [])),
            getTransformMatrix: () => world(index),
            getTextureAnimation: animation,
            getAnimation: animation,
            getEffect: () => undefined,
        };
        for (const key of [...VECTORS, ...NUMBERS, ...WORDS, 'visible']) {
            Object.defineProperty(made, key, {
                get: () => read(index, key),
                set: (value) => write(index, key, value),
            });
        }
        layers[index] = made;
        return made;
    };

    const properties = (script) => {
        const given = scripts[script]?.properties ?? {};
        const values = {};
        const builder = { finish: () => values };
        for (const kind of ['Checkbox', 'Slider', 'Combo', 'Text', 'TextInput', 'Color', 'File']) {
            builder['add' + kind] = (option) => {
                const { name } = option;
                const value = name in given ? given[name] : option.value ?? option.options?.[0]?.value;
                values[name] = kind === 'Color' ? new Vec3(value) : value;
                return builder;
            };
        }
        return builder;
    };

    const later = (fn, ms, every) => {
        if (timers.size >= MOST_TIMERS) throw new Error('too many timers');
        const id = ++timer;
        const wait = Math.max(0, Number(ms) || 0) / 1000;
        timers.set(id, { fn, due: engine.runtime + wait, every: every ? wait : null });
        return () => timers.delete(id);
    };

    const silence = (n) => new Array(Math.min(Number(n) || 0, 64)).fill(0);

    const engine = {
        frametime: 0,
        runtime: 0,
        canvasSize: new Vec2(0),
        screenResolution: new Vec2(0),
        userProperties: {},
        get timeOfDay() {
            const now = new Date();
            return (now.getHours() * 3600 + now.getMinutes() * 60 + now.getSeconds()) / 86400;
        },
        setTimeout: (fn, ms) => later(fn, ms, false),
        setInterval: (fn, ms) => later(fn, ms, true),
        registerAudioBuffers: (n) => ({
            resolution: n, average: silence(n), left: silence(n), right: silence(n),
        }),
        isDesktop: () => true,
        isWallpaper: () => true,
        isScreensaver: () => false,
    };

    // Runs `what` of one script; one that throws is not run again.
    const guard = (script, what) => {
        if (script.failed) return;
        try {
            what();
        } catch (e) {
            script.failed = true;
            errors.push(`${script.name}: ${String(e).slice(0, 200)}`);
        }
    };

    const current = (s) => (s.constant === null ? read(s.object, s.key) : constants[s.constant]);
    const apply = (s, value) => {
        if (value === undefined) return;
        if (s.constant === null) {
            write(s.object, s.key, value);
        } else {
            constants[s.constant] = value;
            changedConstants.add(s.constant);
        }
    };

    const report = () => {
        const out = { objects: {}, constants: {}, errors };
        for (const i of changed) out.objects[i] = objects[i];
        for (const i of changedConstants) {
            const v = constants[i];
            out.constants[i] = typeof v === 'object' ? Object.values(v).map(Number) : [Number(v)];
        }
        changed.clear();
        changedConstants.clear();
        errors = [];
        return JSON.stringify(out);
    };

    const vector = (value) => {
        if (typeof value !== 'string') return value;
        const parts = value.trim().split(/\s+/).length;
        return new ([Vec2, Vec3, Vec4][parts - 2] ?? Vec3)(value);
    };

    globalThis.__host = {
        layer,
        properties,
        // Before the scripts' modules are read: their top level runs then.
        setup(given, width, height) {
            objects = JSON.parse(given);
            for (const o of objects) {
                for (const key of VECTORS) o[key] = new Vec3(...o[key]);
            }
            engine.canvasSize = new Vec2(width, height);
            engine.screenResolution = new Vec2(width, height);
        },
        script(index, meta) {
            const s = { ...JSON.parse(meta), module: null, failed: false };
            if (s.constant !== null) constants[s.constant] = vector(s.value);
            scripts[index] = s;
        },
        module(index, module) { scripts[index].module = module; },
        start() {
            for (const s of scripts) {
                if (!s.module) continue;
                guard(s, () => apply(s, s.module.init?.(current(s))));
            }
            // Nothing is playing, which scripts that wait for a player must hear.
            for (const s of scripts) {
                guard(s, () => s.module?.mediaPlaybackChanged?.({ state: 0 }));
            }
        },
        tick(runtime, frametime) {
            engine.runtime = runtime;
            engine.frametime = frametime;
            for (const [id, t] of [...timers]) {
                if (t.due > runtime || !timers.has(id)) continue;
                if (t.every === null) timers.delete(id);
                else t.due = runtime + t.every;
                try {
                    t.fn();
                } catch (e) {
                    timers.delete(id);
                    errors.push(`a timer: ${String(e).slice(0, 200)}`);
                }
            }
            for (const s of scripts) {
                if (!s.module?.update) continue;
                guard(s, () => apply(s, s.module.update(current(s))));
            }
            return report();
        },
    };

    Object.assign(globalThis, {
        Vec2, Vec3, Vec4, engine,
        shared: {},
        thisScene: {
            getLayer: (name) => {
                const index = objects.findIndex((o) => o.name === name);
                return index < 0 ? undefined : layer(index);
            },
            enumerateLayers: () => objects.map((_, i) => layer(i)),
        },
        input: { cursorWorldPosition: new Vec3(0), cursorScreenPosition: new Vec2(0) },
        localStorage: {
            get: (key) => stored.get(String(key)),
            set: (key, value) => { stored.set(String(key), value); },
            delete: (key) => stored.delete(String(key)),
            clear: () => stored.clear(),
        },
        console: { log() {}, warn() {}, error() {} },
        MediaPlaybackEvent: { PLAYBACK_STOPPED: 0, PLAYBACK_PLAYING: 1, PLAYBACK_PAUSED: 2 },
    });
})();
