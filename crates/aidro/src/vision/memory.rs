//! SAM 2.1 の覚え方（memory bank）。思い出すグラフ（memory_attention）の入力 memory・memory_pos を並べる。
//!
//! ONNX の取得元の README と、その書き出し元の参照の実装（Diffusion Studio の packages/sam2/src/memory.ts。
//! github.com/diffusionstudio/editor のコミット af570c1）のとおりにした。SAM 2 の公式の動画の予測
//! （sam2_base.py の _prepare_memory_conditioned_features）と同じ並びで、形を決めたグラフのために空きを埋める所だけが違う。
//!
//! - memory の行は FRAMES × 4096 のフレームの覚え（1 行 64）と、その後の POINTERS 個の物の手がかり（256 を 64 ずつ
//!   4 行に割る。公式の obj_ptrs.reshape(-1, B, C / 64, 64) と同じ）。
//! - 枠 0 は指したフレーム（時の埋め込みは表の最後の行 6）。枠 1〜6 は覚えた新しい順で、k 個前は行 k − 1。
//!   覚えが足りない枠は、一番新しい覚え（無ければ指したフレーム）を繰り返す。
//! - 物の手がかりは、指したフレーム、覚えた新しい順に 15 個（合わせて 16）。足りない所は最後の物を繰り返す。
//!   時の隔たりは |いまのフレーム − そのフレーム| ÷ 15（公式の min(フレームの数, 16) − 1。映像は終わりが無いので 15）。
//!   その時の埋め込み（pointer_tpos の出力 16×64）を、手がかりごとに 4 行へ繰り返す。
//! - memory_pos のフレームの所は、覚える時の位置の埋め込み（memory_encoder の memory_pos。どのフレームも同じ）に、
//!   枠の時の埋め込みの行を足した物。

use std::collections::VecDeque;

use anyhow::{Context, Result, ensure};

/// 思い出すのに使うフレームの数（指したフレームと、直近の 6 つ。constants.json の memory_frames）
pub const FRAMES: usize = 7;
/// 物の手がかりの数（SAM 2 の max_obj_ptrs_in_encoder）
pub const POINTERS: usize = 16;
/// 覚えの 1 行の長さ（SAM 2 の mem_dim）
pub const MEM_DIM: usize = 64;
/// 物の手がかりの長さ（SAM 2 の hidden_dim）
pub const HIDDEN: usize = 256;
/// 物の手がかり 1 つを割る行の数
const POINTER_ROWS: usize = HIDDEN / MEM_DIM;
/// 時の隔たりを割る数（公式の t_diff_max = min(フレームの数, 16) − 1。追う映像は終わりが無いので 15）
const POINTER_SPAN: f32 = (POINTERS - 1) as f32;

/// 覚えたフレーム 1 つ。
struct Entry {
    frame: u64,
    /// memory_encoder の memory_tokens（tokens × 64）
    tokens: Vec<f32>,
    /// mask_decoder の object_pointer（256）
    pointer: Vec<f32>,
}

pub struct MemoryBank {
    /// 1 フレームの覚えの行の数（4096 = 64×64）
    tokens: usize,
    /// 時の埋め込みの表（FRAMES 行 × 64。constants.json）
    temporal: Vec<Vec<f32>>,
    /// 時の埋め込みの行ごとの memory_pos（位置の埋め込み + その行）。最初に覚えた時に作る
    positions: Vec<Vec<f32>>,
    /// 指したフレーム
    condition: Option<Entry>,
    /// 追って覚えたフレーム（古い順。物の手がかりに使う 15 個まで）
    recent: VecDeque<Entry>,
    /// 使い終わった覚え（作り直さずに使い回す）
    pool: Vec<Entry>,
    /// memory_pos のフレームの所を、覚えた数がいくつの時に並べたか（変わった時だけ並べ直す）
    laid_out: Option<usize>,
    /// 思い出すグラフの入力（rows × 64）
    pub memory: Vec<f32>,
    pub memory_pos: Vec<f32>,
}

impl MemoryBank {
    /// tokens は 1 フレームの覚えの行の数。temporal は時の埋め込みの表（FRAMES 行 × 64）。
    pub fn new(tokens: usize, temporal: Vec<Vec<f32>>) -> Result<Self> {
        ensure!(
            temporal.len() == FRAMES && temporal.iter().all(|row| row.len() == MEM_DIM),
            "SAM 2.1 の時の埋め込みの表が {FRAMES}×{MEM_DIM} ではありません"
        );
        let rows = Self::rows_for(tokens);
        Ok(Self {
            tokens,
            temporal,
            positions: Vec::new(),
            condition: None,
            recent: VecDeque::with_capacity(POINTERS),
            pool: Vec::new(),
            laid_out: None,
            memory: vec![0.0; rows * MEM_DIM],
            memory_pos: vec![0.0; rows * MEM_DIM],
        })
    }

    /// memory・memory_pos の行の数（4096 なら 28736）。
    pub fn rows_for(tokens: usize) -> usize {
        FRAMES * tokens + POINTERS * POINTER_ROWS
    }

    pub fn rows(&self) -> usize {
        Self::rows_for(self.tokens)
    }

    /// 指したフレームがあるか。
    pub fn is_started(&self) -> bool {
        self.condition.is_some()
    }

    /// 覚える時の位置の埋め込み（memory_encoder の memory_pos。tokens × 64）を、まだなら受け取る（どのフレームも同じ）。
    pub fn set_spatial(&mut self, spatial: &[f32]) -> Result<()> {
        if !self.positions.is_empty() {
            return Ok(());
        }
        ensure!(spatial.len() == self.tokens * MEM_DIM, "SAM 2.1 の memory_pos の長さが違います（{}）", spatial.len());
        self.positions = self
            .temporal
            .iter()
            .map(|row| spatial.iter().enumerate().map(|(i, v)| v + row[i % MEM_DIM]).collect())
            .collect();
        self.laid_out = None;
        Ok(())
    }

    /// 指したフレームを覚える（前の覚えは全部忘れる）。
    pub fn condition(&mut self, frame: u64, tokens: &[f32], pointer: &[f32]) -> Result<()> {
        self.reset();
        self.condition = Some(self.retain(frame, tokens, pointer)?);
        Ok(())
    }

    /// 追ったフレームを覚える。物の手がかりに使う 15 個より古い物は忘れる。
    pub fn push(&mut self, frame: u64, tokens: &[f32], pointer: &[f32]) -> Result<()> {
        let entry = self.retain(frame, tokens, pointer)?;
        self.recent.push_back(entry);
        while self.recent.len() > POINTERS - 1 {
            let old = self.recent.pop_front().expect("覚えがある");
            self.pool.push(old);
        }
        Ok(())
    }

    /// 全部忘れる。
    pub fn reset(&mut self) {
        self.pool.extend(self.recent.drain(..));
        self.pool.extend(self.condition.take());
    }

    /// frame（いまのフレーム）のために memory と memory_pos のフレームの所・memory の手がかりの所を並べ、
    /// 手がかりごとの時の隔たり（pointer_tpos の入力）を返す。
    pub fn assemble(&mut self, frame: u64) -> Result<[f32; POINTERS]> {
        let condition = self.condition.as_ref().context("SAM 2.1 に指したフレームがありません")?;
        ensure!(!self.positions.is_empty(), "SAM 2.1 の位置の埋め込みがまだありません");
        let block = self.tokens * MEM_DIM;
        // 枠 0 は指したフレーム、枠 1〜6 は新しい順。足りない枠は枠 1（無ければ枠 0）を繰り返す
        let newest = self.recent.back().unwrap_or(condition);
        for slot in 0..FRAMES {
            let entry = match slot {
                0 => condition,
                _ => self.recent.iter().rev().nth(slot - 1).unwrap_or(newest),
            };
            self.memory[slot * block..(slot + 1) * block].copy_from_slice(&entry.tokens);
        }
        let used = self.recent.len().min(FRAMES - 1);
        if self.laid_out != Some(used) {
            for slot in 0..FRAMES {
                let row = match slot {
                    0 => FRAMES - 1,
                    _ if used == 0 => FRAMES - 1,
                    _ if slot <= used => slot - 1,
                    _ => 0,
                };
                self.memory_pos[slot * block..(slot + 1) * block].copy_from_slice(&self.positions[row]);
            }
            self.laid_out = Some(used);
        }
        // 物の手がかり: 指したフレーム、新しい順。足りない所は最後の物を繰り返す
        let offset = FRAMES * block;
        let mut diffs = [0.0; POINTERS];
        let mut last = condition;
        let mut list = std::iter::once(condition).chain(self.recent.iter().rev());
        for (i, diff) in diffs.iter_mut().enumerate() {
            if let Some(entry) = list.next() {
                last = entry;
            }
            let at = offset + i * HIDDEN;
            self.memory[at..at + HIDDEN].copy_from_slice(&last.pointer);
            *diff = frame.abs_diff(last.frame) as f32 / POINTER_SPAN;
        }
        Ok(diffs)
    }

    /// 物の手がかりの時の埋め込み（pointer_tpos の出力。POINTERS × 64）を、手がかりごとに 4 行へ繰り返して置く。
    pub fn set_pointer_positions(&mut self, positions: &[f32]) -> Result<()> {
        ensure!(positions.len() == POINTERS * MEM_DIM, "pointer_tpos の出力の長さが違います（{}）", positions.len());
        let offset = FRAMES * self.tokens * MEM_DIM;
        for (i, row) in positions.as_chunks::<MEM_DIM>().0.iter().enumerate() {
            for k in 0..POINTER_ROWS {
                let at = offset + (i * POINTER_ROWS + k) * MEM_DIM;
                self.memory_pos[at..at + MEM_DIM].copy_from_slice(row);
            }
        }
        Ok(())
    }

    fn retain(&mut self, frame: u64, tokens: &[f32], pointer: &[f32]) -> Result<Entry> {
        ensure!(tokens.len() == self.tokens * MEM_DIM, "SAM 2.1 の覚えの長さが違います（{}）", tokens.len());
        ensure!(pointer.len() == HIDDEN, "SAM 2.1 の物の手がかりの長さが違います（{}）", pointer.len());
        let mut entry = self.pool.pop().unwrap_or_else(|| Entry { frame, tokens: Vec::new(), pointer: Vec::new() });
        entry.frame = frame;
        entry.tokens.clear();
        entry.tokens.extend_from_slice(tokens);
        entry.pointer.clear();
        entry.pointer.extend_from_slice(pointer);
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 フレームの覚えを 2 行にした小さな表で確かめる。
    const TOKENS: usize = 2;

    fn bank() -> MemoryBank {
        // 時の埋め込みの行 r は、全部 1000 × (r + 1)
        let temporal = (0..FRAMES).map(|r| vec![1000.0 * (r + 1) as f32; MEM_DIM]).collect();
        let mut bank = MemoryBank::new(TOKENS, temporal).unwrap();
        bank.set_spatial(&[0.5; TOKENS * MEM_DIM]).unwrap();
        bank
    }

    /// フレーム f の覚え（全部 f）と手がかり（全部 f + 0.25）。
    fn memory_of(f: u64) -> (Vec<f32>, Vec<f32>) {
        (vec![f as f32; TOKENS * MEM_DIM], vec![f as f32 + 0.25; HIDDEN])
    }

    /// 枠ごとの、覚えの値と時の埋め込みの行。
    fn slots(bank: &MemoryBank) -> Vec<(f32, usize)> {
        let block = TOKENS * MEM_DIM;
        (0..FRAMES)
            .map(|s| {
                let pos = bank.memory_pos[s * block];
                (bank.memory[s * block], ((pos - 0.5) / 1000.0) as usize - 1)
            })
            .collect()
    }

    /// 手がかりごとの値（4 行の頭）。
    fn pointers(bank: &MemoryBank) -> Vec<f32> {
        let offset = FRAMES * TOKENS * MEM_DIM;
        (0..POINTERS).map(|i| bank.memory[offset + i * HIDDEN]).collect()
    }

    #[test]
    fn rows_match_the_graph() {
        assert_eq!(MemoryBank::rows_for(4096), 28736);
    }

    #[test]
    fn only_the_prompted_frame() {
        let mut bank = bank();
        let (t, p) = memory_of(0);
        bank.condition(0, &t, &p).unwrap();
        let diffs = bank.assemble(1).unwrap();
        // 全部の枠が指したフレーム（時の埋め込みは行 6）
        assert_eq!(slots(&bank), vec![(0.0, 6); FRAMES]);
        assert_eq!(pointers(&bank), vec![0.25; POINTERS]);
        assert_eq!(diffs, [1.0 / 15.0; POINTERS]);
    }

    #[test]
    fn newest_first_and_padding() {
        let mut bank = bank();
        let (t, p) = memory_of(0);
        bank.condition(0, &t, &p).unwrap();
        for f in 1..=3 {
            let (t, p) = memory_of(f);
            bank.push(f, &t, &p).unwrap();
        }
        let diffs = bank.assemble(4).unwrap();
        // 枠 1〜3 は 3・2・1（1 個前は行 0）。空きは一番新しい 3（行 0）を繰り返す
        assert_eq!(slots(&bank), vec![(0.0, 6), (3.0, 0), (2.0, 1), (1.0, 2), (3.0, 0), (3.0, 0), (3.0, 0)]);
        // 手がかりは 0・3・2・1、後は最後の 1 を繰り返す
        let mut expect = vec![0.25, 3.25, 2.25, 1.25];
        expect.resize(POINTERS, 1.25);
        assert_eq!(pointers(&bank), expect);
        let mut expect = vec![4.0 / 15.0, 1.0 / 15.0, 2.0 / 15.0, 3.0 / 15.0];
        expect.resize(POINTERS, 3.0 / 15.0);
        assert_eq!(diffs.to_vec(), expect);
    }

    #[test]
    fn keeps_fifteen_recent_and_six_frames() {
        let mut bank = bank();
        let (t, p) = memory_of(0);
        bank.condition(0, &t, &p).unwrap();
        for f in 1..=20 {
            let (t, p) = memory_of(f);
            bank.push(f, &t, &p).unwrap();
        }
        assert_eq!(bank.recent.len(), POINTERS - 1);
        let diffs = bank.assemble(21).unwrap();
        assert_eq!(slots(&bank), vec![(0.0, 6), (20.0, 0), (19.0, 1), (18.0, 2), (17.0, 3), (16.0, 4), (15.0, 5)]);
        let ptrs = pointers(&bank);
        assert_eq!(ptrs[0], 0.25);
        assert_eq!(ptrs[1], 20.25);
        assert_eq!(ptrs[15], 6.25);
        assert_eq!(diffs[0], 21.0 / 15.0);
        assert_eq!(diffs[15], 15.0 / 15.0);
    }

    #[test]
    fn pointer_positions_repeat_four_rows() {
        let mut bank = bank();
        let positions: Vec<f32> = (0..POINTERS).flat_map(|i| vec![i as f32; MEM_DIM]).collect();
        bank.set_pointer_positions(&positions).unwrap();
        let offset = FRAMES * TOKENS * MEM_DIM;
        for row in 0..POINTERS * POINTER_ROWS {
            assert_eq!(bank.memory_pos[offset + row * MEM_DIM], (row / POINTER_ROWS) as f32);
        }
        assert!(bank.set_pointer_positions(&[0.0; 3]).is_err());
    }

    #[test]
    fn reset_forgets_and_reuses() {
        let mut bank = bank();
        assert!(bank.assemble(0).is_err(), "指す前は並べられない");
        let (t, p) = memory_of(0);
        bank.condition(0, &t, &p).unwrap();
        bank.push(1, &t, &p).unwrap();
        bank.reset();
        assert!(!bank.is_started());
        assert_eq!(bank.pool.len(), 2);
        bank.condition(5, &t, &p).unwrap();
        assert_eq!(bank.pool.len(), 1, "使い終わった覚えを使い回す");
        assert!(bank.push(6, &t[1..], &p).is_err(), "長さの違う覚えは受けない");
    }
}
