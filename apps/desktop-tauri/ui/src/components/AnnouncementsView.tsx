import { Fragment } from "react";
import { formatUpdatedAt, linkify } from "../lib/format";
import { useApp } from "../state/AppContext";

export function AnnouncementsView() {
  const {
    t,
    announcements,
    announcementSelection,
    selectAnnouncement,
    dismissAnnouncement,
    refreshAnnouncements,
    openUrl,
  } = useApp();

  const items = announcements?.items ?? [];
  const messages: string[] = [];
  if (announcements?.failed) messages.push(t("公告加载失败，请重试。"));
  if (announcements?.readSaveFailed || announcements?.deleteFailed) {
    messages.push(t("已读或删除状态保存失败，请重试"));
  }
  const unread = announcements?.unread ?? 0;
  const moreHidden = !(announcements?.loaded && items.length < announcements.total);

  return (
    <article className="panel announcements">
      <div className="panel-heading">
        <h2 data-i18n="通知公告">{t("通知公告")}</h2>
        <span id="announcement-unread" className="badge is-unread" hidden={!unread}>
          {unread > 99 ? "99+" : String(unread || "")}
        </span>
      </div>
      <div className="device-id-row">
        <button
          id="announcement-refresh"
          className="ghost"
          type="button"
          data-i18n="刷新公告"
          onClick={() => void refreshAnnouncements("announcement_refresh")}
        >
          {t("刷新公告")}
        </button>
        <button
          id="announcement-read-all"
          className="ghost"
          type="button"
          data-i18n="全部已读"
          disabled={!unread}
          onClick={() => void refreshAnnouncements("announcement_read_all")}
        >
          {t("全部已读")}
        </button>
      </div>
      <p id="announcement-status" className="muted" hidden={messages.length === 0}>
        {messages.join(" ")}
      </p>
      <div
        id="announcement-list"
        className="announcement-list"
        onScroll={(event) => {
          const list = event.currentTarget;
          if (
            !moreHidden &&
            !announcements?.loading &&
            list.scrollHeight - list.scrollTop - list.clientHeight < 80
          ) {
            void refreshAnnouncements("announcement_load_more");
          }
        }}
      >
        {items.length === 0 ? (
          <p className="muted">
            {announcements?.loading
              ? t("加载中…")
              : !announcements?.loaded
                ? t("连接服务器后可获取最新公告。")
                : t("暂无公告")}
          </p>
        ) : (
          items.map((item) => {
            const selected =
              announcementSelection?.id === item.id &&
              announcementSelection.revision === item.revision;
            return (
              <div
                key={item.id + "-" + item.revision}
                className={"announcement-row" + (selected ? " is-selected" : "")}
              >
                <div className="announcement-line">
                  <button
                    type="button"
                    className={"announcement-head" + (item.read ? "" : " is-unread")}
                    onClick={() => selectAnnouncement(item)}
                  >
                    <span className="announcement-dot" hidden={Boolean(item.read)} />
                    <strong>{item.title || ""}</strong>
                    <span className="muted">{formatUpdatedAt(item.updated_at)}</span>
                  </button>
                  <button
                    className="ghost"
                    type="button"
                    data-i18n="删除公告"
                    onClick={(event) => {
                      event.stopPropagation();
                      dismissAnnouncement(item);
                    }}
                  >
                    {t("删除公告")}
                  </button>
                </div>
                {selected ? (
                  <div className="announcement-body">
                    {item.body ? (
                      linkify(item.body).map((token, index) =>
                        token.type === "text" ? (
                          <Fragment key={index}>{token.text}</Fragment>
                        ) : (
                          <Fragment key={index}>
                            <a
                              href="#"
                              onClick={(event) => {
                                event.preventDefault();
                                openUrl(token.url);
                              }}
                            >
                              {token.label}
                            </a>
                            {token.trailing}
                          </Fragment>
                        ),
                      )
                    ) : announcements?.loading ? (
                      t("加载中…")
                    ) : (
                      ""
                    )}
                  </div>
                ) : null}
              </div>
            );
          })
        )}
      </div>
      <button
        id="announcement-more"
        className="ghost"
        type="button"
        data-i18n="加载更多"
        hidden={moreHidden}
        disabled={Boolean(announcements?.loading)}
        onClick={() => void refreshAnnouncements("announcement_load_more")}
      >
        {t("加载更多")}
      </button>
    </article>
  );
}
