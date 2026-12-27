mod editor;
mod property_picker;
pub(crate) use editor::Editor;

use crate::ini::Ini;
use crate::vfs::{FileEntry, SortColumn};
use egui::{Align2, FontId, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};

pub(crate) const MAX_SETS: usize = 29;
const MAX_COLUMNS: usize = 30;
const NAME_WIDTH: f32 = 160.0;
const FIELDS: [(SortColumn, &str, f32); 5] = [
    (SortColumn::Ext, "Extension", 84.0),
    (SortColumn::Size, "Size", 100.0),
    (SortColumn::Date, "Modified", 126.0),
    (SortColumn::Created, "Created", 126.0),
    (SortColumn::Attr, "Attributes", 96.0),
];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Column {
    field: SortColumn,
    title: String,
    width: f32,
    right: bool,
    expression: String,
}

impl Column {
    fn new(field: SortColumn, title: &str, width: f32) -> Self {
        Self { field, title: title.into(), width, right: field == SortColumn::Size, expression: String::new() }
    }

    fn text(&self, entry: &FileEntry) -> String {
        match self.field {
            SortColumn::Ext => entry.ext().to_owned(),
            SortColumn::Size if entry.is_dir && entry.dir_size.is_none() => "<DIR>".into(),
            SortColumn::Size => crate::format::thousands(entry.effective_size()),
            SortColumn::Date => entry.modified.map(crate::format::datetime).unwrap_or_default(),
            SortColumn::Created => entry.created.map(crate::format::datetime).unwrap_or_default(),
            SortColumn::Attr => entry.attr_text(),
            _ => String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Set {
    pub(crate) name: String,
    name_width: f32,
    stretch: bool,
    pub(crate) scroll: bool,
    columns: Vec<Column>,
}

impl Default for Set {
    fn default() -> Self {
        Self {
            name: "Details".into(),
            name_width: NAME_WIDTH,
            stretch: true,
            scroll: true,
            columns: FIELDS.iter().filter(|(field, _, _)| *field != SortColumn::Created)
                .map(|&(field, title, width)| Column::new(field, title, width)).collect(),
        }
    }
}

impl Set {
    pub(crate) fn content_fields(&self) -> Vec<crate::plugins::content::Reference> {
        let mut fields = Vec::new();
        for column in &self.columns {
            evaluate_fields(&column.expression, |field| {
                if !field.builtin() && !fields.contains(&field) { fields.push(field); }
                None
            });
        }
        fields
    }

    pub(crate) fn wfx([fields,headers,widths,options]:[String;4])->Option<Self>{
        let fields=fields.replace("\\n","\n");
        let titles=headers.replace("\\n","\n");
        let mut titles=titles.lines();
        let mut widths=widths.split(',').map(|s|s.trim().parse::<i32>().unwrap_or(20));
        let width=|n:i32| (n.unsigned_abs() as f32 * 4.0).clamp(24.0,1600.0);
        let name_width=width(widths.next().unwrap_or(40));
        let mut columns=vec![Column::new(SortColumn::Ext,"Ext",width(widths.next().unwrap_or(16)))];
        for expression in fields.lines().take(MAX_COLUMNS-1){
            let w=widths.next().unwrap_or(24);
            let mut column=Column::new(SortColumn::Name,titles.next().unwrap_or(expression),width(w));
            column.right=w<0;
            column.expression=expression.into();
            columns.push(column);
        }
        let (auto,scroll)=options.split_once('|').unwrap_or(("-1","1"));
        (columns.len()>1).then_some(Self{name:"WFX".into(),name_width,stretch:auto!="-1",scroll:scroll=="1",columns})
    }
    pub(crate) fn width(&self, available: f32) -> (f32, f32) {
        let metadata: f32 = self.columns.iter().map(|column| column.width).sum();
        let name = if self.stretch { (available - metadata).max(60.0) } else { self.name_width };
        (name, name + metadata)
    }

    pub(crate) fn reference(&self,index:usize)->Option<crate::plugins::content::Reference>{
        crate::plugins::content::Reference::parse(&self.columns.get(index.checked_sub(1)?)?.expression)
    }

    pub(crate) fn sort_column(&self, number: usize) -> Option<SortColumn> {
        if number == 0 { Some(SortColumn::Name) } else { self.columns.get(number - 1).filter(|column| column.expression.is_empty()).map(|column| column.field) }
    }

    pub(crate) fn header(&self, ui: &mut Ui, pal: &crate::theme::Palette, rect: Rect, origin: f32, name_width: f32,
        side: crate::panel::Side, font: &FontId, sort: crate::vfs::SortSpec,plugin_sort:Option<(usize,bool)>) -> Option<(usize, bool, Pos2)> {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, pal.col_header_bg);
        let mut x = origin;
        let mut click = None;
        let fields = std::iter::once((Some(SortColumn::Name), "Name", name_width, false))
            .chain(self.columns.iter().map(|column| (column.expression.is_empty().then_some(column.field), column.title.as_str(), column.width, column.right)));
        for (i, (field, title, width, right)) in fields.enumerate() {
            let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(width, rect.height()));
            x += width;
            let visible = cell.intersect(rect);
            if !visible.is_positive() { continue; }
            let response = ui.interact(visible, egui::Id::unique(("custom-column", side.index(), i)), Sense::click());
            let sorted = plugin_sort.map_or(Some(sort.column)==field,|(index,_)|i==index);
            if sorted || response.hovered() {
                painter.rect_filled(visible, 0.0, if sorted { pal.col_header_sorted } else { pal.hover });
            }
            painter.vline(cell.right() - 0.5, cell.y_range(), Stroke::new(1.0, pal.col_sep));
            let label = if sorted {
                let descending = plugin_sort.map_or(sort.column.descending()!=sort.reverse,|(_,down)|down);
                format!("{} {title}", if descending { "↓" } else { "↑" })
            } else {
                title.to_owned()
            };
            let (anchor, align) = cell_anchor(cell, right);
            painter.with_clip_rect(visible).text(anchor, align, label, font.clone(), pal.text);
            if (response.clicked() || response.secondary_clicked())
                && let Some(point)=response.interact_pointer_pos()
            {
                click = Some((i, response.secondary_clicked(), point));
            }
        }
        painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, pal.border));
        click
    }

    pub(crate) fn draw_row(&self, painter: &egui::Painter, clip: Rect, origin: Pos2, height: f32,
        entry: &FileEntry, font: &FontId, color: egui::Color32,
        mut content: impl FnMut(crate::plugins::content::Reference) -> Option<String>) {
        let mut x = origin.x;
        for column in &self.columns {
            let cell = Rect::from_min_size(pos2(x, origin.y), vec2(column.width, height));
            x += column.width;
            let visible = cell.intersect(clip);
            if !visible.is_positive() { continue; }
            let (anchor, align) = cell_anchor(cell, column.right);
            let value = column.value(entry, &mut content);
            painter.with_clip_rect(visible).text(anchor, align, value, font.clone(), color);
        }
    }
}

impl Column {
    fn value(&self, entry: &FileEntry, content: &mut impl FnMut(crate::plugins::content::Reference) -> Option<String>) -> String {
        if self.expression.is_empty() {
            return self.text(entry);
        }
        evaluate_fields(&self.expression, content)
    }
}

pub(crate) fn evaluate_fields(expression: &str, mut content: impl FnMut(crate::plugins::content::Reference) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = expression;
    while let Some(start) = rest.find("[=") {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find(']') else { break };
        if let Some(field) = crate::plugins::content::Reference::parse(&rest[..=end])
            && let Some(value) = content(field)
        {
            out.push_str(&value);
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

fn cell_anchor(cell: Rect, right: bool) -> (Pos2, Align2) {
    if right { (cell.right_center() - vec2(4.0, 0.0), Align2::RIGHT_CENTER) }
    else { (cell.left_center() + vec2(4.0, 0.0), Align2::LEFT_CENTER) }
}

pub(crate) fn read(ini: &Ini) -> Vec<Set> {
    (0..MAX_SETS).map_while(|i| {
        let section = format!("ColumnSet{i}");
        let name = ini.get(&section, "Name")?.to_owned();
        let width = |key: &str| ini.get(&section, key).and_then(|v| v.parse::<f32>().ok())
            .filter(|value| value.is_finite()).map(|value| value.clamp(20.0, 1600.0));
        let columns = (0..MAX_COLUMNS).map_while(|j| {
            let field = SortColumn::from_index(ini.get_i64(&section, &format!("Field{j}"))?);
            Some(Column {
                field, title: ini.get_or(&section, &format!("Title{j}"), "").to_owned(),
                width: width(&format!("Width{j}")).unwrap_or(100.0),
                right: ini.get_bool(&section, &format!("Right{j}"), false),
                expression: ini.get_or(&section, &format!("Expression{j}"), "").to_owned(),
            })
        }).filter(|column| FIELDS.iter().any(|&(field, _, _)| field == column.field)).collect();
        Some(Set {
            name, name_width: width("NameWidth").unwrap_or(NAME_WIDTH),
            stretch: ini.get_bool(&section, "Stretch", true), scroll: ini.get_bool(&section, "Scroll", true), columns,
        })
    }).collect()
}

pub(crate) fn write(ini: &mut Ini, sets: &[Set]) {
    for (i, set) in sets.iter().enumerate() {
        let section = format!("ColumnSet{i}");
        ini.set(&section, "Name", &set.name);
        ini.set(&section, "NameWidth", set.name_width);
        ini.set(&section, "Stretch", set.stretch as u8);
        ini.set(&section, "Scroll", set.scroll as u8);
        for (j, column) in set.columns.iter().enumerate() {
            ini.set(&section, &format!("Field{j}"), column.field.index());
            ini.set(&section, &format!("Title{j}"), &column.title);
            ini.set(&section, &format!("Width{j}"), column.width);
            ini.set(&section, &format!("Right{j}"), column.right as u8);
            ini.set(&section, &format!("Expression{j}"), &column.expression);
        }
    }
}
