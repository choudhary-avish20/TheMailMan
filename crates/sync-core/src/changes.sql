-- Triggers participate in the same transaction as the sync. Existing caches
-- start with a full list, then consume events after the initial cursor.
CREATE TABLE IF NOT EXISTS mail_changes (
    cursor INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    folder TEXT NOT NULL,
    validity INTEGER NOT NULL,
    uid INTEGER
);
CREATE TRIGGER IF NOT EXISTS change_insert AFTER INSERT ON local_messages BEGIN
    INSERT INTO mail_changes(kind,folder,validity,uid) VALUES('added',NEW.folder,NEW.uid_validity,NEW.uid);
END;
CREATE TRIGGER IF NOT EXISTS change_delete AFTER DELETE ON local_messages BEGIN
    INSERT INTO mail_changes(kind,folder,validity,uid) VALUES('removed',OLD.folder,OLD.uid_validity,OLD.uid);
END;
CREATE TRIGGER IF NOT EXISTS change_flags AFTER UPDATE OF flags ON local_messages
WHEN NEW.flags <> OLD.flags BEGIN
    INSERT INTO mail_changes(kind,folder,validity,uid) VALUES('flags',NEW.folder,NEW.uid_validity,NEW.uid);
END;
CREATE TRIGGER IF NOT EXISTS change_folder_insert AFTER INSERT ON local_folders BEGIN
    INSERT INTO mail_changes(kind,folder,validity) VALUES('folder',NEW.name,NEW.uid_validity);
END;
CREATE TRIGGER IF NOT EXISTS change_folder_delete AFTER DELETE ON local_folders BEGIN
    INSERT INTO mail_changes(kind,folder,validity) VALUES('folder_removed',OLD.name,OLD.uid_validity);
END;
CREATE TRIGGER IF NOT EXISTS change_folder_reset AFTER UPDATE ON local_folders
WHEN NEW.uid_validity <> OLD.uid_validity BEGIN
    INSERT INTO mail_changes(kind,folder,validity) VALUES('reset',NEW.name,NEW.uid_validity);
END;
