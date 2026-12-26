//! Interactive chess board widget: drawing, click/drag moves, promotion picker, arrows.

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, Vec2, vec2};
use shakmaty::{Chess, Color, File, Move, Piece, Position, Rank, Role, Square};

use crate::game::state::move_squares;

const LIGHT: Color32 = Color32::from_rgb(240, 217, 181);
const DARK: Color32 = Color32::from_rgb(181, 136, 99);
const LAST_MOVE: Color32 = Color32::from_rgba_premultiplied(155, 199, 0, 105);
const SELECTED: Color32 = Color32::from_rgba_premultiplied(20, 85, 30, 128);
const PREMOVE: Color32 = Color32::from_rgba_premultiplied(20, 30, 85, 128);
const CHECK: Color32 = Color32::from_rgba_premultiplied(200, 20, 20, 150);
const DOT: Color32 = Color32::from_rgba_premultiplied(20, 85, 30, 110);
pub const ARROW_GREEN: Color32 = Color32::from_rgba_premultiplied(21, 120, 27, 200);
pub const ARROW_BLUE: Color32 = Color32::from_rgba_premultiplied(0, 48, 136, 200);

macro_rules! piece_svgs {
    ($($name:literal),*) => {
        [$((concat!("bytes://pieces/", $name, ".svg"), include_bytes!(concat!("../../assets/pieces/", $name, ".svg")) as &[u8])),*]
    };
}

static PIECES: [(&str, &[u8]); 12] = piece_svgs!(
    "wK", "wQ", "wR", "wB", "wN", "wP", "bK", "bQ", "bR", "bB", "bN", "bP"
);

fn piece_image(piece: Piece) -> egui::Image<'static> {
    let role_idx = match piece.role {
        Role::King => 0,
        Role::Queen => 1,
        Role::Rook => 2,
        Role::Bishop => 3,
        Role::Knight => 4,
        Role::Pawn => 5,
    };
    let idx = role_idx + if piece.color == Color::White { 0 } else { 6 };
    let (uri, bytes) = PIECES[idx];
    egui::Image::from_bytes(uri, bytes)
}

/// Paint a piece image into `rect`.
pub fn paint_piece(ui: &Ui, piece: Piece, rect: Rect, tint: Color32) {
    piece_image(piece).tint(tint).paint_at(ui, rect);
}

/// A piece image as a widget of the given size.
pub fn piece_widget(piece: Piece, size: f32) -> egui::Image<'static> {
    piece_image(piece).fit_to_exact_size(vec2(size, size))
}

pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::King => "King",
        Role::Queen => "Queen",
        Role::Rook => "Rook",
        Role::Bishop => "Bishop",
        Role::Knight => "Knight",
        Role::Pawn => "Pawn",
    }
}

/// Per-board interaction state, owned by the screen showing the board.
#[derive(Default)]
pub struct BoardState {
    selected: Option<Square>,
    drag_from: Option<Square>,
    promotion: Option<Vec<Move>>,
}

impl BoardState {
    pub fn clear(&mut self) {
        *self = BoardState::default();
    }
}

pub struct BoardParams<'a> {
    pub pos: &'a Chess,
    pub flipped: bool,
    /// The player may make legal moves for this color now.
    pub mover: Option<Color>,
    /// The player may queue a premove for this color (when it's not their turn).
    pub premover: Option<Color>,
    pub last_move: Option<(Square, Square)>,
    pub premove: Option<(Square, Square)>,
    pub arrows: Vec<(Square, Square, Color32)>,
}

pub enum BoardOutput {
    Move(Move),
    Premove(Square, Square),
    CancelPremove,
}

struct Geometry {
    rect: Rect,
    sq: f32,
    flipped: bool,
}

impl Geometry {
    fn square_rect(&self, s: Square) -> Rect {
        let (f, r) = (u32::from(s.file()) as f32, u32::from(s.rank()) as f32);
        let (col, row) = if self.flipped {
            (7.0 - f, r)
        } else {
            (f, 7.0 - r)
        };
        Rect::from_min_size(
            self.rect.min + vec2(col * self.sq, row * self.sq),
            Vec2::splat(self.sq),
        )
    }

    fn square_at(&self, p: Pos2) -> Option<Square> {
        if !self.rect.contains(p) {
            return None;
        }
        let col = (((p.x - self.rect.min.x) / self.sq) as u32).min(7);
        let row = (((p.y - self.rect.min.y) / self.sq) as u32).min(7);
        let (f, r) = if self.flipped {
            (7 - col, row)
        } else {
            (col, 7 - row)
        };
        Some(Square::from_coords(File::new(f), Rank::new(r)))
    }
}

/// Legal moves from `from` to `to`, accepting both king-to-g1 and king-onto-rook for castling.
fn matching_moves(pos: &Chess, from: Square, to: Square) -> Vec<Move> {
    pos.legal_moves()
        .into_iter()
        .filter(|m| {
            m.from() == Some(from) && (move_squares(*m).map(|(_, t)| t) == Some(to) || m.to() == to)
        })
        .collect()
}

fn draw_arrow(ui: &Ui, g: &Geometry, from: Square, to: Square, color: Color32) {
    let a = g.square_rect(from).center();
    let b = g.square_rect(to).center();
    let dir = (b - a).normalized();
    let width = g.sq * 0.16;
    let head = g.sq * 0.42;
    let shaft_end = b - dir * head;
    let painter = ui.painter_at(g.rect);
    painter.line_segment([a, shaft_end], Stroke::new(width, color));
    let normal = vec2(-dir.y, dir.x);
    painter.add(egui::Shape::convex_polygon(
        vec![
            b,
            shaft_end + normal * head * 0.55,
            shaft_end - normal * head * 0.55,
        ],
        color,
        Stroke::NONE,
    ));
}

/// Show the board. `size` is the edge length in points.
pub fn board(
    ui: &mut Ui,
    state: &mut BoardState,
    p: &BoardParams,
    size: f32,
) -> Option<BoardOutput> {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click_and_drag());
    let g = Geometry {
        rect,
        sq: size / 8.0,
        flipped: p.flipped,
    };
    let painter = ui.painter_at(rect);
    let pos = p.pos;
    let board = pos.board();
    let mut output = None;

    // ---------------------------------------------------------------- input
    let pointer = response.interact_pointer_pos().or(response.hover_pos());
    let own = |s: Square, c: Option<Color>| c.is_some_and(|c| board.color_at(s) == Some(c));
    let movable = |s: Square| own(s, p.mover) || own(s, p.premover);

    let try_move = |state: &mut BoardState, from: Square, to: Square| -> Option<BoardOutput> {
        if from == to {
            return None;
        }
        if own(from, p.mover) {
            let moves = matching_moves(pos, from, to);
            state.selected = None;
            match moves.len() {
                0 => None,
                1 => Some(BoardOutput::Move(moves[0])),
                _ => {
                    state.promotion = Some(moves);
                    None
                }
            }
        } else if own(from, p.premover) {
            state.selected = None;
            Some(BoardOutput::Premove(from, to))
        } else {
            None
        }
    };

    if let Some(choices) = state.promotion.clone() {
        // Promotion picker swallows input until a choice or cancel.
        if response.clicked() {
            state.promotion = None;
            if let Some(sq) = pointer.and_then(|pt| g.square_at(pt)) {
                let to = choices[0].to();
                let picked = promotion_layout(to)
                    .into_iter()
                    .find(|(s, _)| *s == sq)
                    .and_then(|(_, role)| choices.iter().find(|m| m.promotion() == Some(role)));
                if let Some(m) = picked {
                    output = Some(BoardOutput::Move(*m));
                }
            }
        }
    } else {
        if response.drag_started()
            && let Some(sq) = pointer.and_then(|pt| g.square_at(pt))
            && movable(sq)
        {
            state.drag_from = Some(sq);
            state.selected = Some(sq);
        }
        if response.drag_stopped()
            && let Some(from) = state.drag_from.take()
            && let Some(to) = pointer.and_then(|pt| g.square_at(pt))
        {
            output = try_move(state, from, to);
        }
        if response.clicked() {
            match pointer.and_then(|pt| g.square_at(pt)) {
                Some(to) if state.selected.is_some_and(|from| from != to) => {
                    let from = state.selected.unwrap();
                    let legal_target =
                        own(from, p.mover) && !matching_moves(pos, from, to).is_empty();
                    if legal_target || !movable(to) {
                        output = try_move(state, from, to);
                    } else {
                        state.selected = Some(to);
                    }
                }
                Some(to) if movable(to) && state.selected != Some(to) => {
                    state.selected = Some(to);
                }
                _ => {
                    state.selected = None;
                    if p.premove.is_some() {
                        output = Some(BoardOutput::CancelPremove);
                    }
                }
            }
        }
        if response.secondary_clicked() && p.premove.is_some() {
            output = Some(BoardOutput::CancelPremove);
            state.selected = None;
        }
    }
    // Selection is meaningless if the piece can no longer move.
    if let Some(s) = state.selected
        && !movable(s)
    {
        state.selected = None;
    }

    // ---------------------------------------------------------------- drawing
    for s in Square::ALL {
        let r = g.square_rect(s);
        let light = (u32::from(s.file()) + u32::from(s.rank())) % 2 == 1;
        painter.rect_filled(r, 0.0, if light { LIGHT } else { DARK });
    }
    if let Some((a, b)) = p.last_move {
        painter.rect_filled(g.square_rect(a), 0.0, LAST_MOVE);
        painter.rect_filled(g.square_rect(b), 0.0, LAST_MOVE);
    }
    if let Some((a, b)) = p.premove {
        painter.rect_filled(g.square_rect(a), 0.0, PREMOVE);
        painter.rect_filled(g.square_rect(b), 0.0, PREMOVE);
    }
    if let Some(s) = state.selected {
        painter.rect_filled(g.square_rect(s), 0.0, SELECTED);
    }
    if pos.is_check()
        && let Some(k) = board.king_of(pos.turn())
    {
        let r = g.square_rect(k);
        painter.circle_filled(r.center(), g.sq * 0.48, CHECK);
    }

    // Coordinates.
    let font = egui::FontId::proportional(g.sq * 0.18);
    for i in 0..8u32 {
        let file_sq = Square::from_coords(
            File::new(i),
            if p.flipped { Rank::Eighth } else { Rank::First },
        );
        let r = g.square_rect(file_sq);
        let light = (i + u32::from(file_sq.rank())) % 2 == 1;
        painter.text(
            r.right_bottom() + vec2(-2.0, -1.0),
            egui::Align2::RIGHT_BOTTOM,
            (b'a' + i as u8) as char,
            font.clone(),
            if light { DARK } else { LIGHT },
        );
        let rank_sq = Square::from_coords(if p.flipped { File::H } else { File::A }, Rank::new(i));
        let r = g.square_rect(rank_sq);
        let light = (u32::from(rank_sq.file()) + i) % 2 == 1;
        painter.text(
            r.left_top() + vec2(2.0, 1.0),
            egui::Align2::LEFT_TOP,
            (b'1' + i as u8) as char,
            font.clone(),
            if light { DARK } else { LIGHT },
        );
    }

    let dragging = state.drag_from.filter(|_| response.dragged());
    for (s, piece) in board.clone() {
        if Some(s) == dragging {
            continue;
        }
        paint_piece(ui, piece, g.square_rect(s), Color32::WHITE);
    }

    // Legal destination hints.
    if let Some(from) = state.selected
        && own(from, p.mover)
    {
        for m in pos
            .legal_moves()
            .into_iter()
            .filter(|m| m.from() == Some(from))
        {
            let Some((_, to)) = move_squares(m) else {
                continue;
            };
            let r = g.square_rect(to);
            if m.is_capture() {
                painter.circle_stroke(r.center(), g.sq * 0.44, Stroke::new(g.sq * 0.08, DOT));
            } else {
                painter.circle_filled(r.center(), g.sq * 0.16, DOT);
            }
        }
    }

    for (a, b, c) in &p.arrows {
        draw_arrow(ui, &g, *a, *b, *c);
    }

    if let (Some(from), Some(pt)) = (dragging, ui.ctx().pointer_latest_pos())
        && let Some(piece) = board.piece_at(from)
    {
        let r = Rect::from_center_size(pt, Vec2::splat(g.sq * 1.1));
        paint_piece(ui, piece, r, Color32::WHITE);
    }

    if let Some(choices) = &state.promotion {
        let to = choices[0].to();
        painter.rect_filled(rect, 0.0, Color32::from_black_alpha(120));
        let color = pos.turn();
        for (s, role) in promotion_layout(to) {
            let r = g.square_rect(s);
            painter.circle_filled(r.center(), g.sq * 0.48, Color32::from_gray(230));
            paint_piece(
                ui,
                Piece { color, role },
                r.shrink(g.sq * 0.06),
                Color32::WHITE,
            );
        }
    }

    output
}

/// Squares (toward the board center from the promotion square) for the picker.
fn promotion_layout(to: Square) -> Vec<(Square, Role)> {
    let roles = [Role::Queen, Role::Knight, Role::Rook, Role::Bishop];
    let down = to.rank() == Rank::Eighth;
    roles
        .iter()
        .enumerate()
        .map(|(i, role)| {
            let r = if down { 7 - i as u32 } else { i as u32 };
            (Square::from_coords(to.file(), Rank::new(r)), *role)
        })
        .collect()
}

/// Draw a small static board (for previews).
pub fn mini_board(ui: &mut Ui, pos: &Chess, flipped: bool, size: f32) {
    let mut st = BoardState::default();
    let params = BoardParams {
        pos,
        flipped,
        mover: None,
        premover: None,
        last_move: None,
        premove: None,
        arrows: vec![],
    };
    board(ui, &mut st, &params, size);
}
