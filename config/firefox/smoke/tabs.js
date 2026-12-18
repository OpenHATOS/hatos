// HATOS smoke test page script for the tabs scenario (specs/001-firefox-on-hatos, T063).
// SMOKE: served by scripts/smoke-x86-firefox.py from the host and never shipped.
//
// Each document runs a JavaScript test and a WebAssembly module, then reports its results to
// /report, so the host sees every result. The page at /tabs opens two tabs and a second window.
// The tab at /tab/fail is forced to fail: its WebAssembly traps and its script throws. The other
// documents send a heartbeat after that, which shows that they stayed open.
(function () {
    "use strict";

    var ROLES = {
        "/tabs": "main",
        "/tab/one": "tab-one",
        "/tab/fail": "tab-fail",
        "/window/two": "window-two"
    };
    var FAIL_DELAY_MS = 1000;
    var HEARTBEAT_DELAY_MS = 12000;

    // (func (param i32 i32) (result i32)) exported as "add": local.get 0, local.get 1, i32.add.
    var ADD = new Uint8Array([
        0, 97, 115, 109, 1, 0, 0, 0,
        1, 7, 1, 96, 2, 127, 127, 1, 127,
        3, 2, 1, 0,
        7, 7, 1, 3, 97, 100, 100, 0, 0,
        10, 9, 1, 7, 0, 32, 0, 32, 1, 106, 11
    ]);
    // (func) exported as "boom": unreachable, so calling it traps.
    var BOOM = new Uint8Array([
        0, 97, 115, 109, 1, 0, 0, 0,
        1, 4, 1, 96, 0, 0,
        3, 2, 1, 0,
        7, 8, 1, 4, 98, 111, 111, 109, 0, 0,
        10, 5, 1, 3, 0, 0, 11
    ]);

    var role = ROLES[location.pathname] || "unknown";

    function report(fields) {
        fields.role = role;
        fields.toolbar = window.toolbar.visible;
        return fetch("/report", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(fields)
        }).catch(function () {
            // The host may already have stopped the run.
        });
    }

    function jsTest() {
        var sum = 0;
        for (var i = 1; i <= 100000; i++) {
            sum += i;
        }
        var values = JSON.parse(JSON.stringify({ values: [1, 2, 3] })).values;
        var map = new Map([[1, "one"]]);
        var counter = (function () {
            var n = 0;
            return function () {
                n += 1;
                return n;
            };
        })();
        counter();
        return sum === 5000050000 && values[2] === 3 && map.get(1) === "one" &&
            counter() === 2 && Math.imul(65536, 65536) === 0;
    }

    function wasmAdd() {
        return WebAssembly.instantiate(ADD).then(function (result) {
            return result.instance.exports.add(2, 3) === 5;
        });
    }

    function wasmBoom() {
        return WebAssembly.instantiate(BOOM).then(function (result) {
            return result.instance.exports.boom();
        });
    }

    var js = jsTest() ? "pass" : "fail";
    wasmAdd().then(function (ok) {
        return report({ event: "load", js: js, wasm: ok ? "pass" : "fail" });
    }, function (error) {
        return report({ event: "load", js: js, wasm: "fail: " + error.message });
    }).then(function () {
        if (role === "main") {
            window.open("/tab/one", "_blank");
            window.open("/tab/fail", "_blank");
            window.open("/window/two", "_blank", "popup,width=480,height=320");
        }
        if (role === "tab-fail") {
            report({ event: "failing" }).then(function () {
                setTimeout(function () {
                    // The forced failure: a trap in WebAssembly, then an uncaught error in the page.
                    wasmBoom().catch(function (error) {
                        setTimeout(function () {
                            throw error;
                        }, 0);
                    });
                }, FAIL_DELAY_MS);
            });
        } else {
            setTimeout(function () {
                report({ event: "heartbeat" });
            }, HEARTBEAT_DELAY_MS);
        }
    });
})();
