-- The one person the library's owner marked as themselves. It is a label only.
CREATE TABLE me_designation(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    profile_id TEXT NOT NULL REFERENCES speaker_profiles(id) ON DELETE CASCADE
);
