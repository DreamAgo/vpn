import test from "node:test";
import assert from "node:assert/strict";
import { describeExpiry, nearestExpiry, formatRemaining } from "../src/accessGroups.ts";

const DAY = 86_400_000;
const NOW = new Date(2026, 11, 7, 10, 0).getTime();
const g = (id, expires_at) => ({ group_id: id, group_name: id, expires_at });

test("manual groups are permanent", () => {
  assert.deepEqual(describeExpiry(null, NOW), { tone: "permanent", label: "长期有效", remaining: null });
});
test("grants within seven days warn, later ones are ok, past ones are expired", () => {
  assert.equal(describeExpiry(NOW + 3 * DAY, NOW).tone, "warn");
  assert.equal(describeExpiry(NOW + 3 * DAY, NOW).remaining, "剩 3 天");
  assert.equal(describeExpiry(NOW + 30 * DAY, NOW).tone, "ok");
  assert.equal(describeExpiry(NOW + 30 * DAY, NOW).label, "2027-01-06 10:00 到期");
  assert.equal(describeExpiry(NOW, NOW).tone, "expired");
  assert.equal(describeExpiry(NOW - DAY, NOW).label, "已于 2026-12-06 10:00 到期");
});
test("remaining time falls back to hours and minutes", () => {
  assert.equal(formatRemaining(5 * 3_600_000 + 1), "剩 5 小时");
  assert.equal(formatRemaining(90_000), "剩 2 分钟");
});
test("summary picks the soonest active grant and ignores permanent groups", () => {
  assert.equal(nearestExpiry([g("manual", null)], NOW), null);
  const s = nearestExpiry([g("late", NOW + 40 * DAY), g("manual", null), g("soon", NOW + 2 * DAY), g("old", NOW - DAY)], NOW);
  assert.equal(s.group.group_id, "soon");
  assert.equal(s.others, 2);
});
test("summary shows the latest expired grant when nothing is active", () => {
  const s = nearestExpiry([g("a", NOW - 5 * DAY), g("b", NOW - DAY)], NOW);
  assert.equal(s.group.group_id, "b");
  assert.equal(s.view.tone, "expired");
});
