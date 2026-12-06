use super::*;
use ring::pbkdf2;
use std::num::NonZeroU32;

const DENIED: Error = (
    StatusCode::FORBIDDEN,
    "This link does not allow that action.",
);
const LOCKED: Error = (
    StatusCode::UNAUTHORIZED,
    "Enter the password for this link.",
);

#[derive(FromQueryResult)]
pub(super) struct Access {
    pub plan: String,
    pub role: String,
    locked: bool,
    pub needs_edit_code: bool,
}

pub(crate) const EDIT_CODE_HEADER: &str = "x-plan-edit-code";

pub(super) fn code_digest(code: &str) -> Vec<u8> {
    let normalized: String = code
        .chars()
        .filter(|c| *c != '-' && !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    ring::digest::digest(&ring::digest::SHA256, normalized.as_bytes())
        .as_ref()
        .to_vec()
}

fn supplied_code(headers: &HeaderMap) -> Option<Vec<u8>> {
    headers
        .get(EDIT_CODE_HEADER)?
        .to_str()
        .ok()
        .map(code_digest)
}

pub(super) async fn access(
    db: &impl ConnectionTrait,
    link: &str,
    headers: &HeaderMap,
    write: bool,
) -> Result<Access, Error> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let mut access = Access::find_by_statement(sql(
        "SELECT principal.*, principal.role <> 'view' AND p.edit_code_hash IS NOT NULL AND p.edit_code_hash IS DISTINCT FROM $3 AS needs_edit_code
         FROM (
          SELECT id AS plan, CASE WHEN owner_key IS NULL THEN 'legacy' ELSE 'owner' END AS role, false AS locked
         FROM claim_plan WHERE owner_key=$1 OR (owner_key IS NULL AND id=$1)
         UNION ALL SELECT plan,role, verifier IS NOT NULL AND NOT EXISTS (
           SELECT 1 FROM claim_plan_share_session WHERE link=s.link AND token_hash=sha256(convert_to($2,'UTF8')) AND expires>now())
         FROM claim_plan_share s WHERE s.link=$1) principal JOIN claim_plan p ON p.id=principal.plan",
        [link.into(),token.into(),supplied_code(headers).into()],
    ))
    .one(db).await.map_err(database_error)?.ok_or(NOT_FOUND)?;
    if access.locked {
        return Err(LOCKED);
    }
    if access.needs_edit_code {
        access.role = "view".into();
    }
    if write && access.role == "view" {
        return Err(DENIED);
    }
    Ok(access)
}

pub(super) async fn writer(
    tx: &sea_orm::DatabaseTransaction,
    link: &str,
    headers: &HeaderMap,
) -> Result<Access, Error> {
    // Finish an admitted write before a concurrent password change or revocation returns.
    tx.query_one_raw(sql(
        "SELECT 1 FROM claim_plan_share WHERE link=$1 FOR SHARE",
        [link.into()],
    ))
    .await
    .map_err(database_error)?;
    access(tx, link, headers, true).await
}

#[derive(Deserialize)]
pub(super) struct Setup {
    owner_key: String,
}

// Old plans had no creator identity. The first explicit setup exchanges management
// for a private URL; the previously circulated URL becomes an ordinary edit link.
pub(super) async fn setup(
    State(db): State<DatabaseConnection>,
    Path(id): Path<String>,
    Json(body): Json<Setup>,
) -> Result<StatusCode, Error> {
    let Some(key) = body.owner_key.strip_prefix("o.") else {
        return Err(DENIED);
    };
    if key.len() != 32 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(DENIED);
    }
    let tx = db.begin().await.map_err(database_error)?;
    let result = tx
        .execute_raw(sql(
            "UPDATE claim_plan SET owner_key=$2 WHERE id=$1 AND owner_key IS NULL",
            [id.clone().into(), body.owner_key.clone().into()],
        ))
        .await
        .map_err(database_error)?;
    if result.rows_affected() == 1 {
        tx.execute_raw(sql(
            "INSERT INTO claim_plan_share(link,plan,role) VALUES($1,$1,'edit')",
            [id.into()],
        ))
        .await
        .map_err(database_error)?;
    } else if tx
        .query_one_raw(sql(
            "SELECT 1 FROM claim_plan WHERE id=$1 AND owner_key=$2",
            [id.into(), body.owner_key.into()],
        ))
        .await
        .map_err(database_error)?
        .is_none()
    {
        return Err(DENIED);
    }
    tx.commit().await.map_err(database_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, FromQueryResult)]
pub(super) struct Link {
    link: String,
    role: String,
    protected: bool,
}
pub(super) async fn list(
    State(db): State<DatabaseConnection>,
    Path(owner): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<Link>>, Error> {
    let plan = owner_plan(&db, &owner, &headers).await?;
    Link::find_by_statement(sql(
        "SELECT link,role,verifier IS NOT NULL AS protected FROM claim_plan_share WHERE plan=$1 ORDER BY role",
        [plan.into()],
    ))
    .all(&db).await.map(Json).map_err(database_error)
}
async fn owner_plan(
    db: &impl ConnectionTrait,
    owner: &str,
    headers: &HeaderMap,
) -> Result<String, Error> {
    db.query_one_raw(sql(
        "SELECT id FROM claim_plan WHERE owner_key=$1 AND (edit_code_hash IS NULL OR edit_code_hash=$2)",
        [owner.into(),supplied_code(headers).into()],
    ))
    .await
    .map_err(database_error)?
    .ok_or(DENIED)?
    .try_get("", "id")
    .map_err(database_error)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Manage {
    Create {
        role: String,
        password: Option<String>,
    },
    Password {
        link: String,
        password: Option<String>,
    },
    Revoke {
        link: String,
    },
}
const PASSWORD_ERROR: Error = (StatusCode::BAD_REQUEST, "Use a password of 1 to 256 bytes.");
const ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
static HASH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
async fn password_work<T: Send + 'static>(
    password: String,
    work: impl FnOnce(String) -> T + Send + 'static,
) -> Result<T, Error> {
    if password.is_empty() || password.len() > 256 {
        return Err(PASSWORD_ERROR);
    }
    let slot = HASH_SLOTS
        .try_acquire()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "Please try again shortly."))?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        work(password)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not process password.",
        )
    })
}
async fn verifier(password: Option<String>) -> Result<(Option<String>, Option<Vec<u8>>), Error> {
    let Some(password) = password else {
        return Ok((None, None));
    };
    password_work(password, |password| {
        let salt = nanoid::nanoid!();
        let mut hash = vec![0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ROUNDS,
            salt.as_bytes(),
            password.as_bytes(),
            &mut hash,
        );
        (Some(salt), Some(hash))
    })
    .await
}
pub(super) async fn manage(
    State(db): State<DatabaseConnection>,
    Path(owner): Path<String>,
    headers: HeaderMap,
    Json(action): Json<Manage>,
) -> Result<StatusCode, Error> {
    let plan = owner_plan(&db, &owner, &headers).await?;
    match action {
        Manage::Create { role, password } => {
            if role != "view" && role != "edit" {
                return Err((StatusCode::BAD_REQUEST, "Unknown link role."));
            }
            let (salt, hash) = verifier(password).await?;
            let result = db.execute_raw(sql(
                "INSERT INTO claim_plan_share(link,plan,role,salt,verifier) VALUES($1,$2,$3,$4,$5)
                 ON CONFLICT(plan,role) DO NOTHING",
                [format!("s.{}",nanoid::nanoid!()).into(),plan.into(),role.into(),salt.into(),hash.into()],
            )).await.map_err(database_error)?;
            if result.rows_affected() == 0 {
                return Err((StatusCode::CONFLICT, "This link already exists."));
            }
        }
        Manage::Password { link, password } => {
            let (salt, hash) = verifier(password).await?;
            let tx = db.begin().await.map_err(database_error)?;
            let result = tx.execute_raw(sql(
                "UPDATE claim_plan_share SET salt=$3,verifier=$4,attempted_at=NULL WHERE plan=$1 AND link=$2",
                [plan.into(),link.clone().into(),salt.into(),hash.into()],
            )).await.map_err(database_error)?;
            if result.rows_affected() == 0 {
                return Err(NOT_FOUND);
            }
            tx.execute_raw(sql(
                "DELETE FROM claim_plan_share_session WHERE link=$1",
                [link.into()],
            ))
            .await
            .map_err(database_error)?;
            tx.commit().await.map_err(database_error)?;
        }
        Manage::Revoke { link } => {
            db.execute_raw(sql(
                "DELETE FROM claim_plan_share WHERE plan=$1 AND link=$2",
                [plan.into(), link.into()],
            ))
            .await
            .map_err(database_error)?;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct Unlock {
    password: String,
}
pub(super) async fn unlock(
    State(db): State<DatabaseConnection>,
    Path(link): Path<String>,
    Json(body): Json<Unlock>,
) -> Result<Json<String>, Error> {
    let row = db.query_one_raw(sql(
        "UPDATE claim_plan_share SET attempted_at=now() WHERE link=$1 AND verifier IS NOT NULL
       AND (attempted_at IS NULL OR attempted_at < now()-interval '1 second') RETURNING salt,verifier",
        [link.clone().into()],
    )).await.map_err(database_error)?.ok_or((StatusCode::TOO_MANY_REQUESTS,"Check the link and try again shortly."))?;
    let salt: String = row.try_get("", "salt").map_err(database_error)?;
    let hash: Vec<u8> = row.try_get("", "verifier").map_err(database_error)?;
    let current = salt.clone();
    if !password_work(body.password, move |password| {
        pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ROUNDS,
            current.as_bytes(),
            password.as_bytes(),
            &hash,
        )
        .is_ok()
    })
    .await?
    {
        return Err((StatusCode::UNAUTHORIZED, "Incorrect password."));
    }
    let tx = db.begin().await.map_err(database_error)?;
    // Serialize issuing a session with password changes/revocation after the expensive check.
    tx.query_one_raw(sql(
        "SELECT 1 FROM claim_plan_share WHERE link=$1 AND salt=$2 FOR UPDATE",
        [link.clone().into(), salt.into()],
    ))
    .await
    .map_err(database_error)?
    .ok_or(LOCKED)?;
    tx.execute_raw(sql(
        "DELETE FROM claim_plan_share_session WHERE link=$1 AND expires<=now()",
        [link.clone().into()],
    ))
    .await
    .map_err(database_error)?;
    let token = nanoid::nanoid!(32);
    tx.execute_raw(sql(
        "INSERT INTO claim_plan_share_session(link,token_hash,expires)
         VALUES($1,sha256(convert_to($2,'UTF8')),now()+interval '12 hours')",
        [link.into(), token.clone().into()],
    ))
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::Database;

    #[tokio::test]
    #[ignore = "requires CLAIM_PLANNER_TEST_DATABASE_URL with planner migrations"]
    async fn editing_requires_both_an_eligible_link_and_its_plans_code() {
        let db = Database::connect(std::env::var("CLAIM_PLANNER_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let CreatedPlan { id, edit_code } = CreatedPlan::insert(&db, "Codes test".into(), 32, 32)
            .await
            .unwrap();
        let empty = HeaderMap::new();
        let mut valid = HeaderMap::new();
        valid.insert(
            EDIT_CODE_HEADER,
            edit_code
                .to_ascii_lowercase()
                .replace("-", "")
                .parse()
                .unwrap(),
        );
        let mut wrong = HeaderMap::new();
        wrong.insert(EDIT_CODE_HEADER, "0000-0000".parse().unwrap());
        for headers in [&empty, &wrong] {
            let read = access(&db, &id, headers, false).await.unwrap();
            assert!(read.needs_edit_code);
            assert_eq!(read.role, "view");
            assert_eq!(access(&db, &id, headers, true).await.err(), Some(DENIED));
            assert_eq!(owner_plan(&db, &id, headers).await, Err(DENIED));
        }
        assert_eq!(owner_plan(&db, &id, &valid).await.unwrap(), id);
        for role in ["edit", "view"] {
            manage(
                State(db.clone()),
                Path(id.clone()),
                valid.clone(),
                Json(Manage::Create {
                    role: role.into(),
                    password: None,
                }),
            )
            .await
            .unwrap();
        }
        for link in list(State(db.clone()), Path(id.clone()), valid.clone())
            .await
            .unwrap()
            .0
        {
            assert_eq!(
                access(&db, &link.link, &empty, true).await.err(),
                Some(DENIED)
            );
            let read = access(&db, &link.link, &valid, false).await.unwrap();
            assert_eq!(read.role, link.role);
            assert_eq!(
                access(&db, &link.link, &valid, true).await.is_ok(),
                link.role == "edit"
            );
            assert_eq!(owner_plan(&db, &link.link, &valid).await, Err(DENIED));
        }
        db.execute_raw(sql("DELETE FROM claim_plan WHERE id=$1", [id.into()]))
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires CLAIM_PLANNER_TEST_DATABASE_URL with planner migrations"]
    async fn legacy_link_sessions_and_revocation() {
        let db = Database::connect(std::env::var("CLAIM_PLANNER_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        let id = nanoid::nanoid!();
        db.execute_raw(sql(
            "INSERT INTO claim_plan(id,name) VALUES($1,'Sharing test')",
            [id.clone().into()],
        ))
        .await
        .unwrap();
        let owner = format!(
            "o.{}",
            nanoid::nanoid!(
                32,
                &[
                    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f'
                ]
            )
        );
        let setup_result = setup(
            State(db.clone()),
            Path(id.clone()),
            Json(Setup {
                owner_key: owner.clone(),
            }),
        )
        .await;
        assert_eq!(setup_result, Ok(StatusCode::NO_CONTENT));
        let auth = HeaderMap::new();
        assert_eq!(access(&db, &id, &auth, true).await.unwrap().role, "edit");
        assert_eq!(owner_plan(&db, &id, &auth).await, Err(DENIED));
        let manage = |action| {
            super::manage(
                State(db.clone()),
                Path(owner.clone()),
                HeaderMap::new(),
                Json(action),
            )
        };
        manage(Manage::Create {
            role: "view".into(),
            password: Some("demo".into()),
        })
        .await
        .unwrap();
        let links = list(State(db.clone()), Path(owner.clone()), HeaderMap::new())
            .await
            .unwrap()
            .0;
        let view = links.into_iter().find(|l| l.role == "view").unwrap().link;
        assert_eq!(access(&db, &view, &auth, false).await.err(), Some(LOCKED));
        let token = unlock(
            State(db.clone()),
            Path(view.clone()),
            Json(Unlock {
                password: "demo".into(),
            }),
        )
        .await
        .unwrap()
        .0;
        let mut session = auth.clone();
        session.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        assert_eq!(access(&db, &view, &session, false).await.unwrap().plan, id);
        assert_eq!(access(&db, &view, &session, true).await.err(), Some(DENIED));
        manage(Manage::Password {
            link: view.clone(),
            password: Some("replacement".into()),
        })
        .await
        .unwrap();
        assert_eq!(
            access(&db, &view, &session, false).await.err(),
            Some(LOCKED)
        );
        manage(Manage::Password {
            link: view.clone(),
            password: None,
        })
        .await
        .unwrap();
        assert_eq!(access(&db, &view, &auth, false).await.unwrap().role, "view");
        for link in [&id, &view] {
            manage(Manage::Revoke { link: link.clone() }).await.unwrap();
            assert_eq!(
                access(&db, link, &session, false).await.err(),
                Some(NOT_FOUND)
            );
        }
        assert_eq!(
            access(&db, &owner, &auth, true).await.unwrap().role,
            "owner"
        );
        db.execute_raw(sql("DELETE FROM claim_plan WHERE id=$1", [id.into()]))
            .await
            .unwrap();
    }
}
