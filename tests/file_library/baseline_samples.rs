//! Reusable input and independent expected states. No SQLite, B layout, or editor I/O.
use serde::Serialize;
use writer_core::{
    ByteOffset, EditTransaction, GroupId, InlineObject, ObjectId, ObjectKind, ObjectOp, Revision,
    Selection, SheetId, SheetSnapshot, TableCell, TextEdit, TransactionId,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    Tables,
    Rewrite,
    Scale,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    HoldReader,
    ReleaseReader,
    LoseReceiptAndRetry,
    Restart,
}

pub const SECOND_GROUP: &str = "other";

impl Scenario {
    pub fn size(self) -> usize {
        if self == Self::Scale { 10_000 } else { 1 }
    }

    pub fn queries(self) -> usize {
        if self == Self::Scale { 100 } else { 0 }
    }

    pub fn probe(self, revision: u64) -> Option<Probe> {
        if self != Self::Rewrite {
            return None;
        }
        match revision % 10_000 {
            100 => Some(Probe::HoldReader),
            612 => Some(Probe::ReleaseReader),
            4097 => Some(Probe::LoseReceiptAndRetry),
            9000 => Some(Probe::Restart),
            _ => None,
        }
    }

    pub fn seed(self, i: usize) -> SheetSnapshot {
        self.expected(i, 0)
    }

    // Compute directly from the scenario, without replaying transactions or reading storage.
    pub fn expected(self, i: usize, revision: u64) -> SheetSnapshot {
        assert!(i < self.size());
        let mut objects = Vec::new();
        let source = match self {
            Self::Tables => {
                let mut source = format!("# 合成表格\n{revision:06}\n");
                for n in 0..13 {
                    let start = source.len();
                    source.push_str("(tbl)\n");
                    objects.push(InlineObject {
                        id: ObjectId(format!("table-{n:02}")),
                        start: ByteOffset(start),
                        end: ByteOffset(start + 5),
                        kind: table(n, revision / 137),
                    });
                }
                source.push_str(&"河边试写，风吹过。\n".repeat(580));
                assert!(source.len() <= 16_352);
                source.push_str(&".".repeat(16_352 - source.len()));
                source
            }
            Self::Rewrite => format!("{revision:06}\n{}", "x".repeat(1017)),
            Self::Scale => format!(
                "# 草稿 {:05}\n\n{}{}",
                i / 2,
                "风起时，河岸边有人等过路的船。\nThe river flows.\n".repeat(16),
                "x".repeat(revision as usize)
            ),
        };
        let mut sheet = SheetSnapshot::new(
            SheetId(format!("s-{i:05}")),
            GroupId(if i % 2 == 1 { SECOND_GROUP } else { "inbox" }.into()),
            &source,
        );
        sheet.objects = objects;
        sheet.rev = Revision(revision);
        sheet.created_at = Some(i as i64 + 1);
        sheet
    }

    // Only note zero is edited. Offsets refer to UTF-8 bytes in the previous state.
    pub fn edit(self, before: &SheetSnapshot) -> EditTransaction {
        let revision = before.rev.0 + 1;
        let edit = if self == Self::Scale {
            TextEdit::insert(ByteOffset(before.len_bytes()), "x")
        } else {
            let offset = if self == Self::Tables {
                "# 合成表格\n".len()
            } else {
                0
            };
            TextEdit::replace(
                ByteOffset(offset),
                ByteOffset(offset + 6),
                format!("{revision:06}"),
            )
        };
        let mut tx = EditTransaction::simple_text(
            before,
            edit.clone(),
            Selection::caret(edit.start),
            Selection::caret(ByteOffset(edit.start.0 + edit.replacement.len())),
            false,
            "benchmark",
        );
        tx.id = TransactionId(format!("synthetic-{revision:06}"));
        if self == Self::Tables && revision.is_multiple_of(137) {
            tx.object_ops.push(ObjectOp::UpdateKind {
                id: ObjectId("table-00".to_owned()),
                kind: table(0, revision / 137),
            });
        }
        tx
    }
}

fn table(index: usize, generation: u64) -> ObjectKind {
    let mut rows = vec![vec![TableCell::placeholder("SAMPLE"); 5]; 5];
    rows[0][0] = TableCell::value(format!("实值-{index:02}"));
    if index == 0 {
        rows[1][0] = TableCell::value(format!("修订-{generation:02}"));
    }
    ObjectKind::Table {
        caption: format!("表 {index}"),
        rows,
    }
}

/// Query and expected IDs for a 50-row page. Every title belongs to two different groups.
pub fn query(i: usize) -> (String, Vec<String>) {
    let n = (i * 257) % 5_000;
    let (term, ids) = match i % 4 {
        0 => ("草稿".into(), 0..50),
        1 => ("RIVER".into(), 0..50),
        2 => (format!("草稿 {n:05}"), 2 * n..2 * n + 2),
        _ => ("河".into(), 0..50),
    };
    (term, ids.map(|id| format!("s-{id:05}")).collect())
}
