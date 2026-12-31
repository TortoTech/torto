import SwiftUI

struct LibraryShelf: View {
    @ObservedObject var library: LibraryModel
    @Binding var immersive: Bool
    @Binding var selected: BookSummary?
    @Binding var details: BookSummary?
    let openImport: (ImportDestination?) -> Void
    @AppStorage("shelf.directory") private var directory = false
    @State private var searching = false
    @State private var assigning = false
    @State private var query = ""
    @AppStorage("shelf.filter") private var savedFilter = "all"
    @AppStorage("shelf.group") private var groupID: String?
    @State private var creatingDestination = false
    private var filter: ShelfFilter {
        switch savedFilter {
        case "toRead": .toRead
        case "finished": .finished
        default: .all
        }
    }
    @State private var result: ShelfResult?
    @State private var selecting = false
    @State private var selection: Set<String> = []
    @State private var groupName = ""
    @State private var editing: BookGroup?
    @State private var naming = false
    @State private var deleting: BookGroup?
    @State private var removal: [String] = []
    @Environment(\.colorScheme) private var scheme

    private struct Search: Equatable {
        let books: [BookSummary]
        let shelf: BookGroupsSnapshot
        let filter: ShelfFilter
        let group: String?
        let query: String
        var unfiltered: Bool { filter == .all && group == nil && query.isEmpty }
    }

    private var group: BookGroup? { library.shelf.groups.first { $0.id == groupID } }
    private func importBook() {
        if let group {
            openImport(.group(id: group.id, name: group.name))
        } else {
            switch search.filter {
            case .all: openImport(nil)
            case .toRead: openImport(.toRead)
            case .finished: openImport(.finished)
            }
        }
    }

    private var search: Search {
        Search(books: library.books, shelf: library.shelf,
               filter: searching || directory || group != nil ? .all : filter, group: searching ? nil : group?.id,
               query: searching ? query.trimmingCharacters(in: .whitespacesAndNewlines) : "")
    }
    private struct ShelfResult {
        let request: Search
        let books: [BookSummary]
    }

    private var palette: MobilePalette { MobilePalette(scheme) }
    private var showingDirectory: Bool { directory && group == nil }
    private var hidesTabs: Bool { searching || selecting || group != nil }

    var body: some View {
        let request = search
        let ready = request.unfiltered || result?.request == request
        let books = request.unfiltered ? library.books : (ready ? result?.books ?? [] : [])
        let items = entries(books)
        let ids = items.reduce(into: Set<String>()) { result, item in
            result.formUnion(item.books.lazy.map(\.id))
        }
        VStack(spacing: 0) {
            if let group { groupHeader(group) } else { searchHeader }
            if !searching {
                if selecting { selectionHeader(ids) } else { browseHeader(ids) }
                if group == nil { categories }
            }
            if !ready || library.books.isEmpty && (library.working || library.core == nil && library.error == nil) {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if searching {
                searchResults(books, query: request.query)
            } else if items.isEmpty && !showingDirectory {
                emptyShelf
            } else {
                grid(items)
            }
            if selecting { actions.disabled(!ready || !selection.isSubset(of: ids)) }
        }
        .background(group == nil ? palette.background : palette.surface)
        .onChange(of: hidesTabs, initial: true) { _, hidden in immersive = hidden }
        .task(id: request) {
            guard !request.unfiltered else { result = nil; return }
            do {
                if !request.query.isEmpty { try await Task.sleep(for: .milliseconds(140)) }
                let matches = try await shelfResults(books: request.books, shelf: request.shelf, order: .recent,
                                                     filter: request.filter, group: request.group, query: request.query)
                guard !Task.isCancelled else { return }
                result = ShelfResult(request: request, books: matches)
            } catch {
                guard !Task.isCancelled else { return }
                result = ShelfResult(request: request, books: [])
                library.error = message(error)
            }
        }
        .onChange(of: ready ? ids : nil) { _, ids in if let ids { selection.formIntersection(ids) } }
        .onChange(of: group?.id) { _, id in if id == nil { groupID = nil; finishSelection() } }
        .sheet(isPresented: $assigning) { assignment }
        .shelfGroupNameAlert(isPresented: $naming, name: $groupName, renaming: editing != nil) { name in
            let id = editing?.id
            change { core in
                if let id { return try await core.renameBookGroup(id: id, name: name) }
                return try await core.createBookGroup(name: name)
            }
        }
        .alert(mobileText("删除分组？", "Delete group?"), isPresented: Binding(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } }
        ), presenting: deleting) { item in
            Button(mobileText("删除", "Delete"), role: .destructive) {
                change { try await $0.deleteBookGroup(id: item.id) }
            }
            Button(mobileText("取消", "Cancel"), role: .cancel) {}
        } message: { item in
            Text(mobileText("删除「{n}」后，书籍会留在书架中。", "Books in “{n}” will stay on the shelf.", "\(item.name)"))
        }
        .alert(mobileText("移出书架？", "Remove from library?"), isPresented: Binding(
            get: { !removal.isEmpty }, set: { if !$0 { removal = [] } }
        ), presenting: removal) { ids in
            Button(mobileText("移出书架", "Remove"), role: .destructive) {
                Task {
                    let removed = await library.removeBooks(ids)
                    selection.subtract(removed)
                    if selection.isEmpty { finishSelection() }
                }
            }
            Button(mobileText("取消", "Cancel"), role: .cancel) {}
        } message: { ids in
            Text(mobileText("将移除 {n} 本书的本机副本，云端和其他设备上的副本会保留。", "Remove {n} local copies? Copies in the cloud and on other devices will remain.", "\(ids.count)"))
        }
    }

    private func selectionHeader(_ ids: Set<String>) -> some View {
        let all = selection == ids && !ids.isEmpty
        return HStack {
            Button(all ? mobileText("取消全选", "Deselect all") : mobileText("全选", "Select all")) {
                selection = all ? [] : ids
            }
            Spacer()
            Text(mobileText("已选 {n} 本", "{n} selected", "\(selection.count)"))
            Spacer()
            if selection.count == 1, let book = library.books.first(where: { selection.contains($0.id) }) {
                MobileIconButton(icon: "info", label: mobileText("阅读详情", "Reading details"), size: 22) {
                    finishSelection()
                    details = book
                }
            }
            Button(mobileText("取消", "Cancel"), action: finishSelection)
        }.font(.subheadline).frame(minHeight: 44).padding(.horizontal, 18).disabled(library.working)
    }

    private var actions: some View {
        let ids = Array(selection)
        let unread = Array(selection.subtracting(library.shelf.finishedIds))
        let toRead = Array(selection.subtracting(library.shelf.toReadIds))
        return HStack {
            Button { assigning = true } label: { actionLabel("folder_move", mobileText("分组到…", "Move")) }
            Button { removal = ids } label: { actionLabel("delete", mobileText("移出书架", "Remove")) }
            Button {
                change { try await $0.setShelfToRead(ids: toRead.isEmpty ? ids : toRead, enabled: !toRead.isEmpty) }
            } label: { actionLabel("to_read", toRead.isEmpty && !ids.isEmpty ? mobileText("取消待读", "Unmark") : mobileText("添加到待读", "To Read")) }
            Button {
                change { try await $0.setShelfFinished(ids: unread, finished: true) }
            } label: { actionLabel("check_circle", mobileText("标记为读完", "Finish")) }.disabled(unread.isEmpty)
        }.padding(.vertical, 8).background(palette.surface).disabled(ids.isEmpty || library.working)
    }

    private func actionLabel(_ icon: String, _ title: String) -> some View {
        VStack(spacing: 3) {
            MobileIcon("shelf_action_" + icon, size: 23, tint: icon == "delete" ? .red : palette.icon)
            Text(title).font(.caption).lineLimit(1).minimumScaleFactor(0.7)
        }.frame(maxWidth: .infinity).foregroundStyle(icon == "delete" ? .red : palette.ink)
    }

    private func rename(_ item: BookGroup?) {
        editing = item
        groupName = item?.name ?? ""
        naming = true
    }

    private func change(_ action: @escaping (MobileCore) async throws -> BookGroupsSnapshot) {
        Task { if await library.applyShelfChange(action) { finishSelection() } }
    }

    private func finishSelection() {
        selecting = false
        selection = []
    }

    private var searchHeader: some View {
        let prompt = mobileText("搜索书名或作者", "Search title or author")
        return HStack(spacing: 0) {
            if searching {
                MobileIconButton(icon: "shelf_back", label: mobileText("返回", "Back"), size: 22) {
                    query = ""
                    searching = false
                }
                MobileSearchField(title: prompt, query: $query, clearIcon: "shelf_search_clear",
                                  autofocus: true, dismissOnSubmit: true)
            } else {
                Button { searching = true } label: {
                    HStack(spacing: 7) {
                        MobileIcon("search", size: 20)
                        Text(prompt).font(.system(size: 16)).foregroundStyle(palette.secondary).lineLimit(1)
                        Spacer()
                    }.padding(.horizontal, 12).frame(height: 40).background(palette.raised, in: Capsule())
                }.buttonStyle(.plain).padding(.leading, 18).disabled(selecting)
            }
        }.frame(minHeight: 48).padding(.trailing, 18).padding(.top, 4)
            .animation(.easeInOut(duration: 0.16), value: searching)
    }

    private func groupHeader(_ group: BookGroup) -> some View {
        Text(group.name).font(.headline).lineLimit(1).padding(.horizontal, 52)
            .frame(maxWidth: .infinity, minHeight: 52)
            .overlay(alignment: .leading) {
                MobileIconButton(icon: "shelf_back", label: mobileText("返回", "Back"), size: 22) {
                    if selecting { finishSelection() } else { groupID = nil }
                }
            }
    }

    private func browseHeader(_ ids: Set<String>) -> some View {
        HStack(spacing: 12) {
            if let group {
                Menu {
                    Button { rename(group) } label: {
                        Label(mobileText("修改名称", "Rename group"), image: "symbol-rename_group")
                    }
                    Button(role: .destructive) { deleting = group } label: {
                        Label(mobileText("删除分组", "Delete group"), image: "symbol-delete")
                    }
                } label: { headerAction("edit_group", mobileText("编辑分组", "Edit group")) }
                Spacer()
            } else {
                Text(mobileText("书架", "Library")).font(.system(size: 20, weight: .bold))
                    .lineLimit(1).minimumScaleFactor(0.75)
                    .foregroundStyle(palette.icon).accessibilityAddTraits(.isHeader)
                Spacer(minLength: 0)
            }
            Button(action: importBook) { headerAction("add_circle", mobileText("导入", "Import")) }
                .anchorPreference(key: ImportAnchor.self, value: .bounds) { $0 }
            Button { selecting = true } label: { headerAction("check_circle", mobileText("选择", "Select")) }
                .disabled(ids.isEmpty)
        }.padding(.horizontal, 18).frame(minHeight: 48).disabled(library.working)
    }

    private func headerAction(_ icon: String, _ title: String) -> some View {
        HStack(spacing: 4) {
            MobileIcon(icon, size: 20)
            Text(title).font(.system(size: 14, weight: .medium)).foregroundStyle(palette.icon)
                .lineLimit(1).minimumScaleFactor(0.85)
        }.frame(minHeight: 44).contentShape(Rectangle())
    }

    private var categories: some View {
        ScrollView(.horizontal) {
            HStack(spacing: 10) {
                category(.all, mobileText("全部", "All"))
                category(.toRead, mobileText("待读", "To Read"))
                category(.finished, mobileText("已读完", "Finished"))
                category(nil, mobileText("分组", "Groups"))
            }.padding(.horizontal, 12)
        }.scrollIndicators(.hidden).fixedSize(horizontal: false, vertical: true)
    }

    private func category(_ value: ShelfFilter?, _ title: String) -> some View {
        let active = directory ? value == nil : value == filter
        return Button {
            if !active {
                finishSelection()
                directory = value == nil
                savedFilter = value == .toRead ? "toRead" : value == .finished ? "finished" : "all"
            }
        } label: {
            Text(title).font(.system(size: 14, weight: .bold)).foregroundStyle(active ? palette.accent : palette.secondary)
                .padding(.horizontal, 7).padding(.bottom, 8).frame(minHeight: 48).contentShape(Rectangle())
        }.accessibilityAddTraits(active ? .isSelected : [])
    }

    private var emptyShelf: some View {
        VStack(spacing: 12) {
            if group != nil { Text(mobileText("分组中还没有书籍", "This group is empty")) }
            else if library.books.isEmpty {
                Text(mobileText("书架还是空的", "Your library is empty"))
                Button(mobileText("导入书籍", "Import books"), action: importBook)
            } else { Text(mobileText("当前筛选下没有书籍", "No books match these filters")) }
        }.frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func searchResults(_ books: [BookSummary], query: String) -> some View {
        let finished = Set(library.shelf.finishedIds)
        return ScrollView {
            if !query.isEmpty {
                LazyVStack(spacing: 4) {
                    if books.isEmpty { Text(mobileText("没有匹配的书籍", "No matching books")).padding(24) }
                    ForEach(books, id: \.id) { book in
                        Button { selected = book } label: {
                            HStack(spacing: 14) {
                                cover(book, size: 22).frame(width: 54)
                                VStack(alignment: .leading, spacing: 3) {
                                    matched(book.title, query).font(.headline).foregroundStyle(palette.ink)
                                    if !book.authors.isEmpty { matched(book.authors.joined(separator: " · "), query) }
                                    if finished.contains(book.id) { Text(mobileText("读完", "Finished")) }
                                    else if book.progress > 0 { Text(String(format: "%.1f%%", book.progress * 100)) }
                                }.lineLimit(2).font(.caption).foregroundStyle(palette.secondary)
                                Spacer(minLength: 0)
                            }.padding(10).background(palette.surface, in: .rect(cornerRadius: 10))
                        }.buttonStyle(.plain).disabled(library.working)
                    }
                }.padding(.horizontal, 18).padding(.vertical, 6)
            }
        }.scrollDismissesKeyboard(.immediately)
    }

    private func matched(_ value: String, _ query: String) -> Text {
        var text = AttributedString()
        var tail = value[...]
        while !query.isEmpty, let range = tail.range(of: query, options: .caseInsensitive), !range.isEmpty {
            text += AttributedString(tail[..<range.lowerBound])
            var match = AttributedString(tail[range])
            match.foregroundColor = palette.accent
            text += match
            tail = tail[range.upperBound...]
        }
        text += AttributedString(tail)
        return Text(text)
    }

    private struct Entry: Identifiable {
        let id: String
        let title: String
        let group: BookGroup?
        let books: [BookSummary]

        init(_ book: BookSummary) {
            id = "book-" + book.id
            title = book.title
            group = nil
            books = [book]
        }

        init(_ item: BookGroup, _ members: [BookSummary]) {
            id = "group-" + item.id
            title = item.name
            group = item
            books = members
        }
    }

    private func entries(_ books: [BookSummary]) -> [Entry] {
        guard !searching else { return [] }
        let shelf = library.shelf
        guard group == nil, filter == .all, !shelf.groups.isEmpty else {
            return showingDirectory ? [] : books.map(Entry.init)
        }
        let members = Dictionary(grouping: books) { shelf.assignments[$0.id] }
        if showingDirectory { return shelf.groups.map { Entry($0, members[$0.id] ?? []) } }
        let groups = Dictionary(uniqueKeysWithValues: shelf.groups.map { ($0.id, $0) })
        var emitted = Set<String>()
        return books.compactMap { book in
            guard let id = shelf.assignments[book.id], let item = groups[id] else { return Entry(book) }
            return emitted.insert(id).inserted ? Entry(item, members[id] ?? []) : nil
        }
    }

    @Environment(\.dynamicTypeSize) private var typeSize

    private func grid(_ items: [Entry]) -> some View {
        let finished = Set(library.shelf.finishedIds)
        let column = GridItem(.adaptive(minimum: typeSize >= .xxLarge ? 138 : 92), spacing: 20)
        return ScrollView {
            LazyVGrid(columns: [column], spacing: 22) {
                if showingDirectory && !selecting {
                    Button { rename(nil) } label: {
                        VStack(spacing: 8) {
                            Rectangle().fill(palette.surface).aspectRatio(0.7, contentMode: .fit)
                                .overlay { MobileIcon("add", size: 32) }
                            Text(mobileText("新建分组", "New group")).font(.caption)
                        }
                    }.buttonStyle(.plain)
                }
                ForEach(items) { item in
                    tile(item, finished: finished)
                }
            }.padding(.horizontal, 20).padding(.vertical, 8)
        }.disabled(library.working)
    }

    private func tile(_ entry: Entry, finished: Set<String>) -> some View {
        let ids = Set(entry.books.map(\.id))
        let marked = !ids.isEmpty && ids.isSubset(of: selection)
        let partial = !marked && !selection.isDisjoint(with: ids)
        let tap = {
            if selecting {
                if marked { selection.subtract(ids) } else { selection.formUnion(ids) }
            } else if let item = entry.group { groupID = item.id }
            else { selected = entry.books.first }
        }
        let select = {
            guard !ids.isEmpty else { return }
            selecting = true
            selection.formUnion(ids)
        }
        return VStack(alignment: .leading, spacing: 8) {
            Group {
                if entry.group != nil { folder(entry.books) }
                else if let book = entry.books.first {
                    cover(book, size: 40)
                        .overlay(alignment: .topTrailing) {
                            if finished.contains(book.id) {
                                Text(mobileText("读完", "Finished")).font(.system(size: 9, weight: .medium))
                                    .foregroundStyle(.white).shadow(radius: 1).padding(.horizontal, 4).padding(.vertical, 1)
                                    .background(MobilePalette.hex(0xffa649))
                            }
                        }
                }
            }
            .shadow(color: .black.opacity(0.10), radius: 8, y: 4)
            .overlay(alignment: .bottomTrailing) {
                if selecting {
                    Circle().fill(marked || partial ? palette.active : Color.black.opacity(0.22))
                        .overlay { Circle().strokeBorder(.white, lineWidth: 1.5) }
                        .overlay {
                            if marked { MobileIcon("check", size: 16, tint: .white) }
                            if partial { Capsule().fill(.white).frame(width: 11, height: 2) }
                        }.frame(width: 23, height: 23).padding(5)
                }
            }
            Text(entry.title).font(.system(size: 12, weight: .medium)).lineLimit(1)
        }
        .contentShape(Rectangle())
        .onLongPressGesture { if !selecting { select() } }
        .onTapGesture(perform: tap)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier(entry.id)
        .accessibilityAddTraits(marked ? [.isButton, .isSelected] : .isButton)
        .accessibilityValue(partial ? mobileText("部分已选", "Partially selected") : "")
        .accessibilityAction { tap() }
        .accessibilityAction(named: Text(mobileText("选择", "Select"))) { select() }
        .disabled(selecting && ids.isEmpty)
    }

    private func cover(_ book: BookSummary, size: CGFloat) -> some View {
        BookCover(id: book.id, core: library.core, revision: library.coverRevision,
                  placeholderSize: size, shelfStyle: true)
    }

    private func folder(_ books: [BookSummary]) -> some View {
        Color.white.aspectRatio(0.7, contentMode: .fit).overlay {
            if books.isEmpty { MobileIcon("library", size: 26) }
            else {
                Grid(horizontalSpacing: 5, verticalSpacing: 5) {
                    ForEach(0..<2) { row in
                        GridRow {
                            ForEach(0..<2) { column in
                                let index = row * 2 + column
                                Color.clear.overlay {
                                    if index < books.count { cover(books[index], size: 15).id(books[index].id) }
                                }
                            }
                        }
                    }
                }.padding(.horizontal, 9).padding(.vertical, 11)
            }
        }
    }

    private var assignment: some View {
        let ids = Array(selection)
        return VStack(spacing: 0) {
            Text(mobileText("分组到…", "Move to group")).font(.headline).padding()
            ScrollView {
                LazyVStack(spacing: 0) {
                    if group != nil {
                        assignmentRow("ungroup", mobileText("从分组中移出", "Remove from group")) {
                            assigning = false
                            change { try await $0.setBooksGroup(bookIds: ids, groupId: nil) }
                        }
                    }
                    assignmentRow("add", mobileText("新建分组", "New group")) {
                        groupName = ""
                        creatingDestination = true
                    }
                    ForEach(library.shelf.groups, id: \.id) { item in
                        assignmentRow("folder", item.name, current: item.id == groupID) {
                            assigning = false
                            change { try await $0.setBooksGroup(bookIds: ids, groupId: item.id) }
                        }.disabled(item.id == groupID)
                    }
                }
            }
            Button { assigning = false } label: {
                Text(mobileText("取消", "Cancel")).frame(maxWidth: .infinity, minHeight: 52)
                    .foregroundStyle(.white).background(palette.accent)
            }
        }
        .disabled(library.working)
        .presentationDetents([.medium, .large]).presentationDragIndicator(.visible)
        .shelfGroupNameAlert(isPresented: $creatingDestination, name: $groupName) { name in
            Task {
                // Keep the selection and wait for an explicit destination.
                if !(await library.applyShelfChange({ try await $0.createBookGroup(name: name) })) {
                    assigning = false
                }
            }
        }
    }

    private func assignmentRow(_ icon: String, _ title: String, current: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack {
                MobileIcon(icon, size: 24)
                Text(title).foregroundStyle(palette.ink)
                Spacer()
                if current { MobileIcon("check", size: 18, tint: palette.accent) }
            }.padding(.horizontal, 20).frame(minHeight: 52).contentShape(Rectangle())
        }.accessibilityAddTraits(current ? .isSelected : [])
    }
}

extension View {
    func shelfGroupNameAlert(isPresented: Binding<Bool>, name: Binding<String>, renaming: Bool = false,
                             save: @escaping (String) -> Void) -> some View {
        alert(renaming ? mobileText("修改名称", "Rename group") : mobileText("新建分组", "New group"),
              isPresented: isPresented) {
            TextField(mobileText("分组名称", "Group name"), text: name)
            Button(mobileText("保存", "Save")) {
                save(name.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines))
            }.disabled(name.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            Button(mobileText("取消", "Cancel"), role: .cancel) {}
        }
    }
}
