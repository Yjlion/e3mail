// SPDX-License-Identifier: MPL-2.0
//! The maps and lists QML reads, made from Rust's values.

use cxx_qt_lib::{QDateTime, QList, QMap, QMapPair_QString_QVariant, QString, QStringList, QVariant};

pub type Map = QMap<QMapPair_QString_QVariant>;
pub type List = QList<QVariant>;

pub trait ToVariant {
    fn variant(self) -> QVariant;
}

macro_rules! as_is {
    ($($t:ty),*) => {$(
        impl ToVariant for $t {
            fn variant(self) -> QVariant {
                QVariant::from(&self)
            }
        }
    )*};
}
as_is!(bool, i32, Map, List, QString, QStringList, QDateTime);

/// JavaScript has only doubles, and they hold every id there can be.
impl ToVariant for i64 {
    #[allow(clippy::cast_precision_loss)]
    fn variant(self) -> QVariant {
        QVariant::from(&(self as f64))
    }
}

impl ToVariant for usize {
    fn variant(self) -> QVariant {
        QVariant::from(&i32::try_from(self).unwrap_or(i32::MAX))
    }
}

impl ToVariant for &str {
    fn variant(self) -> QVariant {
        QVariant::from(&QString::from(self))
    }
}

impl ToVariant for &String {
    fn variant(self) -> QVariant {
        self.as_str().variant()
    }
}

impl ToVariant for String {
    fn variant(self) -> QVariant {
        self.as_str().variant()
    }
}

impl<T: ToVariant> ToVariant for Vec<T> {
    fn variant(self) -> QVariant {
        QVariant::from(&list(self))
    }
}

pub fn list<T: ToVariant>(items: impl IntoIterator<Item = T>) -> List {
    let mut out = List::default();
    for i in items {
        out.append(i.variant());
    }
    out
}

pub fn strings(items: impl IntoIterator<Item = impl AsRef<str>>) -> QStringList {
    let mut out = QList::<QString>::default();
    for i in items {
        out.append(QString::from(i.as_ref()));
    }
    QStringList::from(&out)
}

/// `map! { "id": 7, "name": "Ann" }`
macro_rules! map {
    ($($key:literal : $value:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = $crate::value::Map::default();
        $(m.insert(cxx_qt_lib::QString::from($key), $crate::value::ToVariant::variant($value));)*
        m
    }};
}

/// What QML passes in a map.
pub trait Fields {
    fn value(&self, key: &str) -> QVariant;

    fn text(&self, key: &str) -> String {
        self.value(key).value_or_default::<QString>().to_string()
    }
    fn trimmed(&self, key: &str) -> String {
        self.text(key).trim().to_owned()
    }
    fn flag(&self, key: &str) -> bool {
        self.value(key).value_or_default::<bool>()
    }
    fn int(&self, key: &str, otherwise: i32) -> i32 {
        let v = self.value(key);
        if v.is_valid() { v.value_or_default::<i32>() } else { otherwise }
    }
    fn items(&self, key: &str) -> List {
        self.value(key).value_or_default::<List>()
    }
}

impl Fields for Map {
    fn value(&self, key: &str) -> QVariant {
        self.get(&QString::from(key)).unwrap_or_default()
    }
}
