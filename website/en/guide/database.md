# Databases

Create a database connection in the session manager or [import one from Navicat or dbx](/en/guide/migration). For inspection, set the session to **read-only**. This restriction also applies to queries through MCP.

## Connect to a database

| Family | Supported databases |
| --- | --- |
| MySQL | MySQL, MariaDB, TiDB, OceanBase, Doris, StarRocks |
| PostgreSQL | PostgreSQL, Amazon Redshift, openGauss, Greenplum |
| Other SQL engines | SQLite, SQL Server, ClickHouse |
| Document and key-value stores | MongoDB (including replica sets), Redis |

Network connections support TLS, SSH jump hosts, proxies and [remote nodes](/en/guide/remote-node). You can paste an address such as `postgres://user@host/db` into Quick Connect.

## Browse tables and indexes

Select a database or schema in the tree to list its tables, views and collections. Double-click a table to open its data. Depending on the engine, the object panel shows row count, size, indexes, storage engine, creation time, comments and DDL.

<DocImage src="/media/database.jpg" alt="PostgreSQL object tree and editable data grid" width="1114" height="753" />

Right-click an ordinary table or collection in the object tree to **Drop table**. Right-click a database to **Drop database**. Both actions permanently remove the object and its data and ask for explicit confirmation. Read-only connections, views and SQLite files do not show the corresponding delete entry. MongoDB collections and databases use their native drop operations and remain subject to database permissions.

## Run SQL

Use `Ctrl+Enter` to run the selection or, if nothing is selected, the statement at the cursor. Pin a result tab to keep it, or use `Alt+Enter` to open a new result tab.

| Shortcut | Action |
| --- | --- |
| `Ctrl+Enter` | Run the selection or current statement |
| `Alt+Enter` | Show results in a new tab |
| `Ctrl+\` | Run the current line |
| `Ctrl+Shift+\` | Run from the beginning to the cursor |
| `F5` | Run the entire script |
| `Ctrl+Shift+E` | Explain a query in MySQL, PostgreSQL, ClickHouse or SQLite |
| `Ctrl+Shift+U` / `Ctrl+Shift+L` | Convert text to upper or lower case |
| `Ctrl+O` / `Ctrl+S` | Open or save an SQL file |

The editor completes database, table and column names. It also supports formatting, comments, find and replace. Each editor tab has its own transaction. Nexterm asks for confirmation before `DROP`, `TRUNCATE` or an update or delete without `WHERE`.

## Edit or export rows

Filter and sort the grid to find rows. Group conditions with parentheses or filter by a cell value. Double-click a cell to edit it, or add or delete rows. **Save** commits pending changes together in one transaction.

Import CSV or export CSV, TSV, Excel, JSON and SQL `INSERT` statements.

## Compare, sync and transfer tables

Open both connections in the same Nexterm window. Right-click a database, schema or ordinary table in the tree, or a table in the object list. You can also select two databases or tables on one connection. Each side uses its own TLS, proxy, SSH jump host or remote node. Read-only connections can serve as sources and participate in comparisons.

These tools work with ordinary tables in MySQL, MariaDB, PostgreSQL, SQLite and SQL Server. Both sides must use the same SQL driver family. Check the preview for differences in types, collations and DDL between versions or compatible servers.

### Compare structure

1. Choose the databases and schemas. Tables match by name. Change **Target table** to map a table to a different name.
2. Select **Compare** to review tables, columns, defaults, comments, primary keys, indexes and foreign keys. For a renamed column, select an unmatched column on each side and choose **Map as rename**.
3. Select the proposed changes. Drops, type changes and constraint changes start unchecked. Some operations, including SQLite changes that require rebuilding the table, are marked **Manual change**. Save the SQL, export a JSON report, or choose **Open in target editor** to review and run the script.

<DocImage src="/media/db-schema-en.webp" alt="Column matching, risk indicators and the proposed SQL for the target" width="1485" height="1170" />

The comparison only sees objects accessible to the current account. Check privileges, dependencies, foreign keys and drops. An object may be missing from the list because the account lacks access. Views, triggers, routines, grants and some vendor-specific attributes are outside the comparison scope.

### Compare data and apply selected changes

Select multiple tables for a summary of inserts, updates, target-only rows and identical rows. Click a table to read it again. Select a single table to customize the shared primary or non-null unique key, exclude columns and apply filters to both sides. Verify that each key represents the same entity in both databases, especially for independently generated IDs.

Click a row to inspect both values. Select changes and check **SQL preview**. To include deletions, first enable **Allow deleting target-only rows**. Deletion stops if the key still exists outside the source filter. After confirmation Nexterm repeats the comparison and locks and checks target rows within the write transaction. Stale previews, write errors and unexpected affected counts stop the operation. Triggers and cascading constraints may affect additional rows.

<DocImage src="/media/db-data-en.webp" alt="Row differences in two settings tables with one update selected and deletion disabled" width="1485" height="1170" />

- The hidden SQLite rowid, nullable unique keys, partial indexes and expression indexes cannot serve as match keys. Only compatible, same-name ordinary columns are compared. Excluded columns use target defaults on insert.
- Comparisons are limited to 50,000 rows and 32 MiB per side per table, with a separate 16 MiB difference preview limit. Use filters for larger tables. Previews and reports mark abbreviated values. Comparisons and writes use full values.
- Direct writes require a writable target. MySQL-family targets require InnoDB. Check existing PostgreSQL sequences after writing explicit IDs.

### Transfer and SQL export

Choose **Database connection** to create new tables or append matching columns to compatible tables. Preview the DDL, query and expected row count. Creation never overwrites an existing table. Appending never replaces existing rows. Select a single table to filter rows.

Parents are copied first. Each table commits independently. Previously committed tables remain after cancellation or failure. MySQL commits table creation separately, so an empty table may remain if insertion fails. Cyclic references, complex constraints and specialized objects need manual review.

Choose **SQL file** to export structure, data or both for selected tables to one UTF-8 script. Transfer and export read full values including large text and binary columns. Tables may be read at different times. Treat exports and difference reports as sensitive data.

### Export a data dictionary

Export selected tables to Markdown, HTML or Excel. The document lists table and column comments, types, defaults, keys, indexes and foreign keys. It reads metadata only. For PDF, open the HTML file in a browser and print to PDF.

## MongoDB and Redis

For MongoDB, expand embedded documents, inspect indexes and use the `mongosh`-style editor with the same execution shortcuts as SQL. Save to commit document edits. Import JSON or CSV.

For Redis, scan keys by pattern and type. Edit strings, hashes, lists, sets and sorted sets in the viewer or use the Redis command line.
