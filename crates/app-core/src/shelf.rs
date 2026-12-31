use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    Recent,
    Progress,
    Title,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    ToRead,
    Finished,
}

/// Folder imports offer reading states and user groups in one picker. Only
/// user groups have an ID. The display name is never used to assign books.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportDestination {
    ToRead,
    Finished,
    Group { id: String, name: String },
}

impl From<&crate::sync::BookGroupState> for ImportDestination {
    fn from(group: &crate::sync::BookGroupState) -> Self {
        Self::Group { id: group.id.clone(), name: group.name.clone() }
    }
}

impl ImportDestination {
    /// Use only the IDs returned by the final manifest commit, after deduplication.
    pub fn apply(
        &self,
        store: Option<&crate::sync::SyncStore>,
        added_ids: &[String],
    ) -> crate::sync::SyncResult<()> {
        if added_ids.is_empty() {
            return Ok(());
        }
        let store = || store.ok_or("Local reading database unavailable");
        match self {
            Self::ToRead => store()?.set_to_read(added_ids, true),
            Self::Finished => crate::statistics::set_shelf_finished(added_ids, true),
            Self::Group { id, .. } => store()?.set_books_group(added_ids, Some(id)),
        }
    }
}

impl Filter {
    pub fn matches(self, to_read: bool, finished: bool) -> bool {
        match self {
            Self::All => true,
            Self::ToRead => to_read,
            Self::Finished => finished,
        }
    }
}

pub fn matches_group(group: Option<&str>, selected_group: Option<&str>) -> bool {
    selected_group.is_none() || selected_group == group
}

pub fn matches_query(title: &str, authors: &[String], normalized_query: &str) -> bool {
    normalized_query.is_empty()
        || title.to_lowercase().contains(normalized_query)
        || authors
            .iter()
            .any(|author| author.to_lowercase().contains(normalized_query))
}

pub struct BookOrder<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub added_at: u64,
    pub last_read: u64,
    pub progress: f64,
}

fn recent(left: &BookOrder<'_>, right: &BookOrder<'_>) -> Ordering {
    right
        .added_at
        .max(right.last_read)
        .cmp(&left.added_at.max(left.last_read))
        .then_with(|| right.added_at.cmp(&left.added_at))
        .then_with(|| left.id.cmp(right.id))
}

pub fn sort_books<T>(books: &mut [T], order: Order, key: impl Fn(&T) -> BookOrder<'_>) {
    if order == Order::Title {
        books.sort_by_cached_key(|book| {
            let book = key(book);
            (book.title.to_lowercase(), book.id.to_owned())
        });
    } else {
        books.sort_by(|left, right| {
            let left = key(left);
            let right = key(right);
            match order {
                Order::Progress => right.progress.total_cmp(&left.progress),
                _ => Ordering::Equal,
            }
            .then_with(|| recent(&left, &right))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shelf_order_supports_recent_progress_and_case_insensitive_title() {
        let a = ("a", "beta", 10, 4, 0.1);
        let b = ("b", "Alpha", 3, 12, 0.8);
        let c = ("c", "ALPHA", 9, 0, 0.1);
        let mut books = [a, b, c];
        for (order, expected) in [
            (Order::Recent, [b, a, c]),
            (Order::Progress, [b, a, c]),
            (Order::Title, [b, c, a]),
        ] {
            sort_books(
                &mut books,
                order,
                |&(id, title, added_at, last_read, progress)| BookOrder {
                    id,
                    title,
                    added_at,
                    last_read,
                    progress,
                },
            );
            assert_eq!(books, expected);
        }
        books[2].4 = 1.0;
        sort_books(
            &mut books,
            Order::Progress,
            |&(id, title, added_at, last_read, progress)| BookOrder {
                id,
                title,
                added_at,
                last_read,
                progress,
            },
        );
        assert_eq!(books[0].0, "a");
    }

    #[test]
    fn shelf_matches_chinese_titles_authors_and_group_and_status_together() {
        assert!(matches_query("阅读心理", &[], "阅读"));
        assert!(matches_query(
            "Language",
            &["Noam Chomsky".into()],
            "chomsky"
        ));
        assert!(!matches_query("Markets", &["Adam Smith".into()], "reading"));
        assert!(matches_group(Some("work"), Some("work")) && Filter::Finished.matches(false, true));
        assert!(!matches_group(None, Some("work")));
        assert!(matches_group(Some("work"), None));
        assert!(!Filter::ToRead.matches(false, true));
    }
}
