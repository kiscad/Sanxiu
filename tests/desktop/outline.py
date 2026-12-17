#!/usr/bin/env python3
"""Exercise nested outlines with keyboard and pointer in a private X11 session.

Run like x11.py. Each edit is checked against a separate SQLite reader and
the same vault is reopened. Only the pointer case uses 1360×840 coordinates.
"""

from pathlib import Path
from time import sleep

from PIL import ImageChops
from x11 import Case, digest, main, require

PLAN = "  - Plan\n    - Notes\n    - Examples"
SEED = f"- Outline\n{PLAN}\n  - Write\n- Review"
CHILD = "  - abc"
DRAFT = SEED.replace(PLAN, f"{CHILD}\n{PLAN}")


class Outline(Case):
    def check(self, label, body, revision):
        self.expect(label, [body])
        result = self.record["checks"][-1]
        result["expected_revs"] = [revision]
        result["ok"] &= result["head_revs"] == [revision]
        require(result["ok"], f"Unexpected revision after {label}")

    def frame(self, label):
        # Allow the sidebar debounce to settle before comparing the same
        # screen with the subtree expanded, collapsed and expanded again.
        sleep(0.4)
        return self.shot(label)

    def branches(self):
        self.record["outline_sha256"] = digest(Path(__file__).read_bytes())
        self.seed(SEED)
        with self.open():
            self.key("ctrl+Home", "End", "Return")
            self.check("first_child", SEED.replace(PLAN, f"  - \n{PLAN}"), 1)
            self.type_text("abc")
            self.check("typed", DRAFT, 4)
            self.frame("typed")

            for step, prefix, rev in (
                ("todo", "[ ] ", 5),
                ("doing", "[-] ", 6),
                ("done", "[x] ", 7),
                ("plain", "", 8),
            ):
                self.key("ctrl+Return")
                self.check(step, DRAFT.replace("abc", prefix + "abc"), rev)
                self.frame(step)

            # From abc, traverse to Plan using only visible rows. Moving Plan
            # must carry both children, and preserve the caret on their parent.
            self.key("Down", "alt+shift+Down")
            moved = DRAFT.replace(f"{PLAN}\n  - Write", f"  - Write\n{PLAN}")
            self.check("move_down", moved, 9)
            self.frame("moved")
            self.key("alt+shift+Up")
            self.check("move_up", DRAFT, 10)
            self.key("Tab")
            nested = DRAFT.replace(PLAN, "\n".join("  " + s for s in PLAN.splitlines()))
            self.check("indent_branch", nested, 11)
            self.frame("nested")
            self.key("shift+Tab")
            self.check("outdent_branch", DRAFT, 12)
            self.key("ctrl+z")
            self.check("undo_outdent", nested, 13)
            self.key("ctrl+shift+z")
            self.check("redo_outdent", DRAFT, 14)

            self.key("ctrl+Home", "End")
            expanded = self.frame("expanded")
            self.key("ctrl+Up")
            folded = self.frame("folded")
            self.check("fold_is_view_only", DRAFT, 14)
            self.key("ctrl+Down")
            restored = self.frame("restored")
            self.check("expand_is_view_only", DRAFT, 14)

            def difference(frame):
                diff = ImageChops.difference(expanded, frame).convert("L")
                return sum(diff.histogram()[24:])

            # A full branch disappearing must change more than a caret, and
            # the second expansion should reconstruct its original appearance.
            change, drift = difference(folded), difference(restored)
            self.record["fold_changed_pixels"] = change
            self.record["expand_drift_pixels"] = drift
            require(change > 500, "The branch did not visibly collapse")
            require(drift < change / 10, "Expansion did not restore the outline")

            # Down must skip every hidden descendant of Outline. Type into
            # Review to verify the actual editing target, then undo the probe.
            self.key("ctrl+Up")
            self.frame("refolded")
            self.key("Down", "End", "x")
            self.check("skip_descendants", DRAFT + "x", 15)
            self.key("ctrl+z")
            self.check("undo_visible_edit", DRAFT, 16)
            self.key("ctrl+Home", "ctrl+Down")
        with self.open():
            self.check("reopened", DRAFT, 16)
            self.frame("reopened")

    def continuation(self):
        self.record["outline_sha256"] = digest(Path(__file__).read_bytes())
        self.seed(SEED)
        with self.open():
            self.key("ctrl+Home", "End", "ctrl+Up")
            self.frame("folded")
            self.key("Return")
            sibling = SEED.replace("- Review", "- \n- Review")
            self.check("after_entire_branch", sibling, 1)
            self.type_text("key")
            self.check("text", sibling.replace("- \n", "- key\n"), 4)
            self.key("shift+Return")
            self.type_text("line")
            continuation = sibling.replace("- \n", "- key\n  line\n")
            self.check("soft_return", continuation, 9)
            self.frame("soft_return")
            self.key("Return")
            self.check(
                "next_sibling", continuation.replace("- Review", "- \n- Review"), 10
            )
            # An empty top-level item exits the list on the following Return.
            self.key("Return")
            plain = continuation.replace("- Review", "\n- Review")
            self.check("leave_list", plain, 11)
            self.type_text("end")
            final = plain.replace("\n\n", "\nend\n")
            self.check("plain_paragraph", final, 14)
        with self.open():
            self.check("reopened", final, 14)
            self.frame("reopened")

    def ordered(self):
        self.record["outline_sha256"] = digest(Path(__file__).read_bytes())
        roots = (
            "1. 打开一只股票的历史行情\n2. 实现逐日推进\n"
            "3. 完成一次完整的买入、卖出和资金结算\n4. 保存和恢复训练状态\n"
            "5. 增加交易复盘\n6. 增加指标扩展能力"
        )
        tail = "\n7. 统计收益\n8. 计算回撤\n9. 导出报告"
        self.seed(roots + tail)
        with self.open():
            # Nest below 6 in the middle of a list. Each Tab must return
            # the following roots to their original numbers.
            self.key(
                "ctrl+End", "Up", "Up", "Up", "End", "Return", "Tab", "s", "m", "a"
            )
            branch = roots + "\n  1. sma"
            self.check("first_ordered_child", branch + tail, 5)
            self.key("Return", "Tab", "5", "d")
            branch += "\n    1. 5d"
            self.check("first_ordered_grandchild", branch + tail, 9)
            self.key("Return", "shift+Tab", "r", "s", "i")
            branch += "\n  2. rsi"
            self.check("resume_child_numbering", branch + tail, 14)

            self.key("Return", "Tab", "minus", "space", "g", "a", "i", "n")
            self.key("Return", "l", "o", "s", "s")
            branch += "\n    - gain\n    - loss"
            self.check("bullets_under_ordered_item", branch + tail, 27)
            self.frame("mixed")
            self.key("Return", "Return")
            self.check("leave_bullets", branch + "\n  3. " + tail, 29)
            self.key("Return", "t", "e", "s", "t")
            final = branch + "\n7. test\n8. 统计收益\n9. 计算回撤\n10. 导出报告"
            self.check("resume_root_numbering", final, 34)
            self.frame("renumbered")
        with self.open():
            self.check("reopened", final, 34)
            self.frame("reopened")

    def boundaries(self):
        self.record["outline_sha256"] = digest(Path(__file__).read_bytes())
        self.seed(SEED)
        with self.open():
            self.key("ctrl+Home", "End", "ctrl+Up", "Delete")
            self.frame("delete_reveals")
            self.check("delete_does_not_remove_hidden_text", SEED, 0)
            self.key("ctrl+Up", "Right", "BackSpace")
            self.frame("backspace_reveals")
            self.check("backspace_does_not_remove_hidden_text", SEED, 0)
            # The rightward jump over the collapsed branch must have placed
            # the caret immediately after the next sibling's invisible prefix.
            self.key("x")
            self.check("next_visible_start", SEED.replace("Review", "xReview"), 1)
            self.key("ctrl+z")
            self.check("undo_visible_edit", SEED, 2)
            self.key("ctrl+End", "ctrl+Return", "End", "Return")
            tasks = SEED.replace("Review", "[ ] Review\n- ")
            self.check("new_plain_sibling_after_task", tasks, 4)
            self.key("ctrl+Return")
            tasks += "[ ] "
            self.check("mark_new_item", tasks, 5)
            self.type_text("new")
            self.check("type_after_hidden_prefix", tasks + "new", 8)
            self.key("Home", "BackSpace")
            self.check("join_visible_items", tasks.removesuffix("\n- [ ] ") + "new", 9)
            self.key("ctrl+z")
            self.check("undo_join", tasks + "new", 10)
        with self.open():
            self.check("reopened", tasks + "new", 10)
            self.frame("reopened")

    def selection(self):
        self.record["outline_sha256"] = digest(Path(__file__).read_bytes())
        pair = f"{PLAN}\n  - Write"
        moved = DRAFT.replace(f"{CHILD}\n{pair}", f"{pair}\n{CHILD}")
        nested = DRAFT.replace(pair, "\n".join("  " + s for s in pair.splitlines()))
        self.seed(DRAFT)
        with self.open():
            # Plan is a single branch even though it spans three physical rows.
            self.key("ctrl+Home", "Down", "Down", "alt+Down")
            single = self.frame("plan")
            self.key("alt+Down")
            both = self.frame("plan_write")
            self.key("alt+Up")
            shrunk = self.frame("plan_again")
            # Ignore the fading scrollbar along the right-hand edge.
            region = (0, 0, single.width - 20, single.height)
            extra = ImageChops.difference(single, both).crop(region).convert("L")
            drift = ImageChops.difference(single, shrunk).crop(region).convert("L")
            require(sum(extra.histogram()[8:]) > 1000, "Write was not highlighted")
            require(sum(drift.histogram()[8:]) < 100, "Selection did not shrink")
            self.key("alt+Down")
            self.check("select_forward", DRAFT, 0)
            self.key("alt+shift+Up")
            self.check("move_pair_up", moved, 1)
            self.frame("moved_up")
            self.key("alt+shift+Down")
            self.check("move_pair_down", DRAFT, 2)
            self.key("Tab")
            self.check("indent_pair", nested, 3)
            self.frame("nested")
            # Escape restores a caret in the original anchor item's body.
            self.key("Escape", "x")
            self.check("exit_forward", nested.replace("Plan", "xPlan"), 4)
            self.key("ctrl+z")
            self.check("undo_probe", nested, 5)

            # Select the same siblings backwards from Write. Moving the
            # selection must retain its direction so Escape returns to Write.
            self.key("Down", "Down", "Down", "alt+Up", "alt+Up")
            self.frame("write_plan")
            self.check("select_backward", nested, 5)
            self.key("shift+Tab")
            self.check("outdent_pair", DRAFT, 6)
            self.key("alt+shift+Up")
            self.check("move_backward_pair", moved, 7)
            self.key("Escape", "x")
            final = moved.replace("Write", "xWrite")
            self.check("exit_backward", final, 8)
            self.frame("exited")
        with self.open():
            self.check("reopened", final, 8)
            self.frame("reopened")

    def drag(self, label, start, end, cancel=False):
        x, y = start
        dx, dy = end[0] - x, end[1] - y
        move = ("xdotool", "mousemove", "--window", self.window)
        self.run(*move, str(x), str(y), "mousedown", "1")
        try:
            for n in range(1, 7):
                self.run(*move, str(x + dx * n // 6), str(y + dy * n // 6))
                sleep(0.06)
            self.frame(label)
            if cancel:
                self.key("Escape")
                sleep(0.15)
        finally:
            self.run("xdotool", "mouseup", "1")

    def check_gutter(self, expanded, collapsed):
        # Measure the marker cross-sections rather than matching a font or
        # relying on a particular renderer's antialiasing of edge pixels.
        def diameter(frame, x, y):
            # Compare the marker with its row. A focused row uses a light tint.
            background = frame.getpixel((x - 10, y))[0]
            return sum(
                frame.getpixel((i, y))[0] < background - 12
                for i in range(x - 10, x + 10)
            )

        dots = [
            diameter(expanded, 603 + level * 18, 107 + i * 28)
            for i, level in enumerate((0, 1, 2, 2, 1, 0))
        ]
        halo = diameter(collapsed, 621, 135)
        rails = [
            all(
                expanded.getpixel((x, y))[0] < 245
                and expanded.getpixel((x - 1, y))[0] > 250
                and expanded.getpixel((x + 1, y))[0] > 250
                for y in range(start, end)
            )
            for x, start, end in ((602, 122, 234), (620, 150, 206))
        ]
        ok = all(5 <= n <= 7 for n in dots) and 15 <= halo <= 17 and all(rails)
        self.record["checks"].append(
            {"step": "gutter", "dots": dots, "halo": halo, "rails": rails, "ok": ok}
        )
        require(ok, "Unexpected dot sizes, fold indicator or missing ancestor guide")

    def pointer(self):
        self.record["outline_sha256"] = digest(Path(__file__).read_bytes())
        task = "  - [ ] Write"
        initial = SEED.replace("  - Write", task)
        self.seed(initial)
        with self.open():
            # GPUI at 1×, 28 px row advance, 18 px indent. Keep the mouse
            # away from the dot when comparing to exclude its hover ring.
            move = ("xdotool", "mousemove", "--window", self.window, "870", "430")
            self.run(*move)
            before = self.frame("expanded")
            self.click(621, 135)
            self.run(*move)
            folded = self.frame("collapsed")
            self.check("click_fold", initial, 0)
            self.check_gutter(before, folded)
            self.click(621, 135)
            self.run(*move)
            restored = self.frame("expanded_again")
            self.check("click_expand", initial, 0)
            # Notes and Examples should vanish, and Write and Review move up.
            region = (600, 150, 790, 268)
            changed = ImageChops.difference(before, folded).crop(region).convert("L")
            self.record["descendant_pixels"] = sum(changed.histogram()[24:])
            require(self.record["descendant_pixels"] > 500, "Items did not fold")
            require(
                ImageChops.difference(before, restored).crop(region).getbbox() is None,
                "Clicking again did not restore nested rows",
            )
            self.click(641, 219)
            self.check("click_done", initial.replace("[ ]", "[x]"), 1)
            self.frame("completed")
            self.click(641, 219)
            self.check("click_todo", initial, 2)
            self.drag("drag_into_self", (621, 135), (716, 163))
            self.check("reject_descendant", initial, 2)
            # Task text starts at x=655. Drop 15 px in for a sibling, 23 px in
            # for a child, on either side of the 18 px indent threshold.
            self.drag("drag_cancel", (621, 135), (670, 226), cancel=True)
            self.check("cancel_drag", initial, 2)
            self.drag("drag_after", (621, 135), (670, 226))
            moved = initial.replace(f"{PLAN}\n{task}", f"{task}\n{PLAN}")
            self.check("move_after_write", moved, 3)
            self.frame("reordered")
            self.drag("drag_child", (621, 163), (678, 135))
            nested = moved.replace(PLAN, "\n".join("  " + s for s in PLAN.splitlines()))
            self.check("reparent_under_write", nested, 4)
            self.frame("reparented")
            self.key("ctrl+z")
            self.check("undo_drag", moved, 5)
            self.key("ctrl+shift+z")
            self.check("redo_drag", nested, 6)
        with self.open():
            self.check("reopened", nested, 6)
            self.frame("reopened")


if __name__ == "__main__":
    raise SystemExit(
        main(
            Outline,
            (
                "branches",
                "continuation",
                "ordered",
                "boundaries",
                "selection",
                "pointer",
            ),
        )
    )
