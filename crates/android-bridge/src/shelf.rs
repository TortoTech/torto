use std::{collections::HashSet, sync::Arc};

use rebook_app_core::shelf::{self, BookOrder, Filter, Order};

use crate::{BookGroupsSnapshot, BookSummary, MobileCore, Result, cloud, error, services, work};

#[derive(Clone, Copy, uniffi::Enum)]
pub enum ShelfOrder {
    Recent,
    Progress,
    Title,
}

#[derive(Clone, Copy, uniffi::Enum)]
pub enum ShelfFilter {
    All,
    ToRead,
    Finished,
}

impl BookSummary {
    pub(crate) fn shelf_order(&self) -> BookOrder<'_> {
        BookOrder {
            id: &self.id,
            title: &self.title,
            added_at: self.added_at,
            last_read: self.last_read,
            progress: self.progress,
        }
    }
}

#[uniffi::export]
pub async fn shelf_results(
    mut books: Vec<BookSummary>,
    shelf: BookGroupsSnapshot,
    order: ShelfOrder,
    filter: ShelfFilter,
    group: Option<String>,
    query: String,
) -> Result<Vec<BookSummary>> {
    work(move || {
        let order = match order {
            ShelfOrder::Recent => Order::Recent,
            ShelfOrder::Progress => Order::Progress,
            ShelfOrder::Title => Order::Title,
        };
        let filter = match filter {
            ShelfFilter::All => Filter::All,
            ShelfFilter::ToRead => Filter::ToRead,
            ShelfFilter::Finished => Filter::Finished,
        };
        let to_read: HashSet<_> = shelf.to_read_ids.iter().map(String::as_str).collect();
        let finished: HashSet<_> = shelf.finished_ids.iter().map(String::as_str).collect();
        let query = query.trim().to_lowercase();
        books.retain(|book| {
            filter.matches(
                to_read.contains(book.id.as_str()),
                finished.contains(book.id.as_str()),
            ) && shelf::matches_group(
                shelf.assignments.get(&book.id).map(String::as_str),
                group.as_deref(),
            ) && shelf::matches_query(&book.title, &book.authors, &query)
        });
        shelf::sort_books(&mut books, order, BookSummary::shelf_order);
        Ok(books)
    })
    .await
}

#[uniffi::export]
impl MobileCore {
    pub async fn set_shelf_to_read(
        self: Arc<Self>,
        ids: Vec<String>,
        enabled: bool,
    ) -> Result<BookGroupsSnapshot> {
        work(move || {
            services::store()?
                .set_to_read(&ids, enabled)
                .map_err(error)?;
            cloud::library_changed(&self)?;
            crate::load_book_groups_snapshot()
        })
        .await
    }

    pub async fn set_shelf_finished(
        self: Arc<Self>,
        ids: Vec<String>,
        finished: bool,
    ) -> Result<BookGroupsSnapshot> {
        work(move || {
            rebook_app_core::statistics::set_shelf_finished(&ids, finished).map_err(error)?;
            cloud::reading_status_changed(&self)?;
            crate::load_book_groups_snapshot()
        })
        .await
    }
}
