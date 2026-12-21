const assert = require("node:assert/strict");
const test = require("node:test");
const collect = require("./ui_element.js");

function element(attrs = {}) {
  return {getAttribute: name => attrs[name] ?? null, value: "private", textContent: "private"};
}

test("collect nearest named React owner without props or DOM contents", () => {
  const button = element({"data-testid": "submit-button"});
  button.__reactFiber$test = {type: "button", return: {
    type: {render: function SubmitButton() {}}, memoizedProps: {value: "private"},
    return: {type: function Checkout() {}}
  }};
  assert.deepEqual(collect(button), {origin: "react", component: "SubmitButton"});
});

test("DOM hints are bounded and React is optional", () => {
  assert.deepEqual(collect(element({"data-testid":"submit-button"})), {origin:"dom", marker:"submit-button"});
  assert.deepEqual(collect(element({"data-testid":"user@example.com"})), {origin:"dom"});
  const node = element({"data-cgrx-component":"NoticeCard"});
  assert.deepEqual(collect(node), {origin:"dom", component:"NoticeCard"});
  const cycle = element();
  cycle.__reactFiber$test = {type:"div"};
  cycle.__reactFiber$test.return = cycle.__reactFiber$test;
  assert.deepEqual(collect(cycle), {origin:"dom"});
});
