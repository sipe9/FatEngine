import assert from "node:assert/strict";
import { test } from "node:test";
import { evalArithmetic } from "./arithmetic.ts";
import { clampNumber, formatNumber, stepFor, tidy } from "./numbers.ts";

test("arithmetic with precedence, parentheses and unary signs", () => {
  assert.equal(evalArithmetic("5+5"), 10);
  assert.equal(evalArithmetic(" 2 * (3 - 1) "), 4);
  assert.equal(evalArithmetic("1+2*3"), 7);
  assert.equal(evalArithmetic("-0.5/2"), -0.25);
  assert.equal(evalArithmetic("--3"), 3);
  assert.equal(evalArithmetic(".5"), 0.5);
  assert.equal(evalArithmetic("1e3"), 1000);
  assert.equal(evalArithmetic("2.5e-1"), 0.25);
});

test("a leading * or / applies to the current value", () => {
  assert.equal(evalArithmetic("*2", 3), 6);
  assert.equal(evalArithmetic("/4", 3), 0.75);
  assert.equal(evalArithmetic("*2"), null, "no current value");
});

test("anything else is not arithmetic", () => {
  for (const text of ["", "   ", "abc", "1+", "(1", "1)", "2**3", "1/0", "0/0", "5 px"]) {
    assert.equal(evalArithmetic(text), null, text);
  }
});

test("numbers show rounded, with a float keeping one decimal", () => {
  assert.equal(formatNumber(5), "5.0");
  assert.equal(formatNumber(0.25), "0.25");
  assert.equal(formatNumber(0.123456), "0.123");
  assert.equal(formatNumber(0.123456, { decimals: 5 }), "0.12346");
  assert.equal(formatNumber(7.6, { integer: true }), "8");
  assert.equal(formatNumber(-0.0001), "0.0");
});

test("clamping, steps and tidying", () => {
  assert.equal(clampNumber(5, { min: 0, max: 1 }), 1);
  assert.equal(clampNumber(-5, { min: 0 }), 0);
  assert.equal(clampNumber(2.6, { integer: true }), 3);
  assert.equal(stepFor({ min: 0, max: 1 }), 0.001);
  assert.equal(stepFor({ min: 0, max: 100000 }), 100);
  assert.equal(stepFor({ integer: true }), 1);
  assert.equal(stepFor({}), 0.1);
  assert.equal(tidy(0.1 + 0.2), 0.3);
});
