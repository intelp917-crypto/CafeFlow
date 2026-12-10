use std::collections::HashMap;

use anyhow::{Context, Result};
use cafeflow_domain::{MODULE_DEFINITIONS, ModuleKey};
use sqlx::{Any, Row, Transaction};
use uuid::Uuid;

use crate::database::Database;
use crate::password::{hash_password, now_iso};

#[derive(Debug, Clone)]
pub struct SeedOptions {
    pub admin_username: String,
    pub admin_password: String,
    pub demo_staff: bool,
    pub demo_menu: bool,
}

const PERMISSIONS: &[(&str, &str, &str)] = &[
    ("dashboard.read", "مشاهده داشبورد", "dashboard"),
    ("catalog.read", "مشاهده منو و محصولات", "catalog"),
    ("catalog.write", "مدیریت منو و محصولات", "catalog"),
    ("layout.read", "مشاهده میزها و طبقات", "layout"),
    ("layout.write", "مدیریت میزها و طبقات", "layout"),
    ("orders.read", "مشاهده سفارش‌ها", "orders"),
    ("orders.write", "ثبت و ویرایش سفارش", "orders"),
    ("orders.cancel", "لغو سفارش", "orders"),
    ("orders.discount", "اعمال تخفیف روی سفارش", "orders"),
    ("prep.read", "مشاهده صف آماده‌سازی", "prep"),
    ("prep.update", "تغییر وضعیت آماده‌سازی", "prep"),
    ("payments.read", "مشاهده پرداخت‌ها", "payments"),
    ("payments.create", "ثبت پرداخت و تسویه", "payments"),
    ("payments.refund", "بازگشت وجه", "payments"),
    ("reservations.read", "مشاهده رزروها", "reservations"),
    ("reservations.write", "مدیریت رزروها", "reservations"),
    ("discounts.read", "مشاهده تخفیف‌ها و QR", "discounts"),
    ("discounts.write", "مدیریت تخفیف‌ها و QR", "discounts"),
    ("users.read", "مشاهده کارکنان", "users"),
    ("users.write", "مدیریت کارکنان", "users"),
    ("roles.read", "مشاهده نقش‌ها", "users"),
    ("roles.write", "مدیریت نقش‌ها و دسترسی‌ها", "users"),
    ("modules.read", "مشاهده وضعیت ماژول‌ها", "system"),
    ("modules.manage", "فعال/غیرفعال کردن ماژول‌ها", "system"),
    ("settings.read", "مشاهده تنظیمات", "system"),
    ("settings.write", "تغییر تنظیمات سیستم", "system"),
    ("audit.read", "مشاهده گزارش رویدادها", "security"),
    ("approvals.read", "مشاهده صف تأیید", "security"),
    ("approvals.decide", "تأیید یا رد درخواست‌ها", "security"),
    ("sessions.manage", "مدیریت نشست‌های ورود", "security"),
    ("reports.read", "مشاهده گزارش‌های مدیریتی", "reports"),
    ("inventory.read", "مشاهده انبار", "inventory"),
    ("inventory.write", "مدیریت انبار", "inventory"),
    ("finance.read", "مشاهده امور مالی", "finance"),
    ("finance.write", "ثبت تراکنش مالی", "finance"),
    ("crm.read", "مشاهده مشتریان", "crm"),
    ("crm.write", "مدیریت مشتریان و باشگاه مشتریان", "crm"),
    ("shifts.read", "مشاهده شیفت‌ها", "shifts"),
    ("shifts.write", "مدیریت شیفت‌ها", "shifts"),
    ("messages.read", "مشاهده مرکز پیام", "messages"),
    ("messages.write", "ارسال پیام و مدیریت قالب‌ها", "messages"),
];

const ROLES: &[(&str, &str, &str)] = &[
    (
        "super_admin",
        "مدیر ارشد",
        "دسترسی کامل به تمام بخش‌های سیستم",
    ),
    (
        "manager",
        "مدیر رستوران",
        "مدیریت عملیات، کارکنان و گزارش‌ها",
    ),
    (
        "cashier",
        "صندوق‌دار",
        "تسویه سفارش‌ها، ثبت پرداخت و صدور رسید",
    ),
    (
        "waiter",
        "گارسون",
        "مدیریت میزهای تحت مسئولیت و ثبت سفارش مشتری",
    ),
    (
        "barista",
        "باریستا",
        "آماده‌سازی نوشیدنی‌ها و مدیریت صف باریستا",
    ),
    (
        "kitchen",
        "آشپزخانه",
        "آماده‌سازی غذاها و مدیریت صف آشپزخانه",
    ),
    (
        "inventory_manager",
        "مسئول انبار",
        "مدیریت مواد اولیه، موجودی و خرید",
    ),
    (
        "accountant",
        "حسابدار",
        "مشاهده و ثبت اطلاعات مالی و گزارش‌های فروش",
    ),
];

const DEMO_STAFF: &[(&str, &str, &str, &str)] = &[
    ("manager", "مدیر رستوران", "مدیر رستوران", "manager"),
    ("cashier", "صندوق‌دار", "صندوق‌دار", "cashier"),
    ("waiter", "گارسون", "گارسون", "waiter"),
    ("barista", "باریستا", "باریستا", "barista"),
    ("kitchen", "آشپزخانه", "آشپزخانه", "kitchen"),
];

pub async fn is_seeded(database: &Database) -> Result<bool> {
    let row = sqlx::query("SELECT COUNT(*) AS n FROM users")
        .fetch_one(&database.pool)
        .await?;
    Ok(row.get::<i64, _>("n") > 0)
}

/// Idempotent bootstrap: roles, permissions, one administrator, module
/// defaults and the singleton settings row. The catalog/layout demo dataset is
/// intentionally a separate migration because it is much larger.
pub async fn seed_database(database: &Database, options: &SeedOptions) -> Result<bool> {
    if is_seeded(database).await? {
        return Ok(false);
    }

    // An empty password means "no env-created admin": the first admin is then
    // created through the install-key wizard on /staff/login.
    let admin_hash = if options.admin_password.trim().is_empty() {
        None
    } else {
        Some(
            hash_password(&options.admin_password)
                .map_err(anyhow::Error::msg)
                .context("hash گذرواژه مدیر")?,
        )
    };
    let now = now_iso();
    let mut tx = database.pool.begin().await?;

    let mut role_ids: HashMap<String, String> = HashMap::new();
    for (key, name_fa, description_fa) in ROLES {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO roles (id, key, name_fa, description_fa, is_system, created_at)
             VALUES ($1, $2, $3, $4, 1, $5)
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(&id)
        .bind(*key)
        .bind(*name_fa)
        .bind(*description_fa)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        role_ids.insert((*key).to_string(), id);
    }
    // Re-read in case a previous partial seed created rows with different ids.
    let role_rows = sqlx::query("SELECT id, key FROM roles")
        .fetch_all(&mut *tx)
        .await?;
    for row in role_rows {
        role_ids.insert(row.get("key"), row.get("id"));
    }

    let mut permission_ids: HashMap<String, String> = HashMap::new();
    for (key, name_fa, group) in PERMISSIONS {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO permissions (id, key, name_fa, group_key, created_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(&id)
        .bind(*key)
        .bind(*name_fa)
        .bind(*group)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        permission_ids.insert((*key).to_string(), id);
    }
    let permission_rows = sqlx::query("SELECT id, key FROM permissions")
        .fetch_all(&mut *tx)
        .await?;
    for row in permission_rows {
        permission_ids.insert(row.get("key"), row.get("id"));
    }

    let admin_role = role_ids
        .get("super_admin")
        .ok_or_else(|| anyhow::anyhow!("نقش super_admin ساخته نشد"))?;
    for permission_id in permission_ids.values() {
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(admin_role)
        .bind(permission_id)
        .execute(&mut *tx)
        .await?;
    }
    // The manager gets the same operational basket for the first release; the
    // granular role map is ported with the RBAC parity wave.
    if let Some(manager_role) = role_ids.get("manager") {
        for permission_id in permission_ids.values() {
            sqlx::query(
                "INSERT INTO role_permissions (role_id, permission_id) VALUES ($1, $2)
                 ON CONFLICT DO NOTHING",
            )
            .bind(manager_role)
            .bind(permission_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    grant_role_subset(
        &mut tx,
        &role_ids,
        &permission_ids,
        "cashier",
        &[
            "dashboard.read",
            "orders.read",
            "payments.read",
            "payments.create",
            "payments.refund",
            "layout.read",
            "catalog.read",
            "discounts.read",
            "orders.discount",
            "reports.read",
        ],
    )
    .await?;
    grant_role_subset(
        &mut tx,
        &role_ids,
        &permission_ids,
        "waiter",
        &[
            "dashboard.read",
            "layout.read",
            "layout.write",
            "catalog.read",
            "orders.read",
            "orders.write",
            "prep.read",
            "reservations.read",
            "reservations.write",
        ],
    )
    .await?;
    grant_role_subset(
        &mut tx,
        &role_ids,
        &permission_ids,
        "barista",
        &[
            "dashboard.read",
            "prep.read",
            "prep.update",
            "orders.read",
            "catalog.read",
        ],
    )
    .await?;
    grant_role_subset(
        &mut tx,
        &role_ids,
        &permission_ids,
        "kitchen",
        &[
            "dashboard.read",
            "prep.read",
            "prep.update",
            "orders.read",
            "catalog.read",
        ],
    )
    .await?;

    if let Some(admin_hash) = &admin_hash {
        let admin_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO users (id, username, full_name, password_hash, is_active, must_change_password, created_at, updated_at)
             VALUES ($1, $2, $3, $4, 1, 0, $5, $5)
             ON CONFLICT DO NOTHING",
        )
        .bind(&admin_id)
        .bind(options.admin_username.trim().to_lowercase())
        .bind("مدیر سیستم")
        .bind(admin_hash)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let admin_row = sqlx::query("SELECT id FROM users WHERE username = $1")
            .bind(options.admin_username.trim().to_lowercase())
            .fetch_one(&mut *tx)
            .await?;
        let admin_id: String = admin_row.get("id");
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(&admin_id)
        .bind(admin_role)
        .execute(&mut *tx)
        .await?;
    }

    if options.demo_staff {
        let demo_hash = hash_password("CafeFlow@1404").map_err(anyhow::Error::msg)?;
        for (username, full_name, _position, role) in DEMO_STAFF {
            let id = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO users (id, username, full_name, password_hash, is_active, must_change_password, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, 1, 0, $5, $5)
                 ON CONFLICT DO NOTHING",
            )
            .bind(&id)
            .bind(*username)
            .bind(*full_name)
            .bind(&demo_hash)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            if let Some(role_id) = role_ids.get(*role) {
                let user_row = sqlx::query("SELECT id FROM users WHERE username = $1")
                    .bind(*username)
                    .fetch_one(&mut *tx)
                    .await?;
                let user_id: String = user_row.get("id");
                sqlx::query(
                    "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
                )
                .bind(user_id)
                .bind(role_id)
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    sqlx::query(
        "INSERT INTO settings (id, restaurant_name_fa, updated_at)
         VALUES ('singleton', 'کافه‌فلو', $1)
         ON CONFLICT DO NOTHING",
    )
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    for definition in MODULE_DEFINITIONS {
        sqlx::query(
            "INSERT INTO module_settings (key, is_enabled, updated_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(definition.key.as_str())
        .bind(if definition.default_enabled { 1 } else { 0 })
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    }

    if options.demo_menu {
        seed_demo_catalog(&mut tx, &now).await?;
        seed_demo_tables(&mut tx, &now).await?;
    }

    tx.commit().await?;
    Ok(true)
}

/// The demo catalog's categories, in menu order.
const DEMO_CATEGORIES: &[(&str, &str, &str, i64)] = &[
    ("demo-cat-coffee", "قهوه و نوشیدنی", "coffee", 0),
    ("demo-cat-cold", "نوشیدنی سرد", "cold-drinks", 1),
    ("demo-cat-tea", "چای و دمنوش", "tea", 2),
    ("demo-cat-juice", "آبمیوه و شیک", "juice", 3),
    ("demo-cat-breakfast", "صبحانه", "breakfast", 4),
    ("demo-cat-mains", "غذای اصلی", "mains", 5),
    ("demo-cat-food", "کیک و غذا", "food", 6),
];

/// One row of the demo menu. Ids are stable, so the catalog can be extended on
/// an existing installation without duplicating anything.
struct DemoProduct {
    id: &'static str,
    category: &'static str,
    name_fa: &'static str,
    search_key: &'static str,
    price: i64,
    department: &'static str,
    prep: i64,
    description: &'static str,
    image: &'static str,
    sort_order: i64,
}

// A flat row of the demo catalogue; splitting it into a struct would only move
// the same ten columns into one more place.
#[allow(clippy::too_many_arguments)]
const fn product(
    id: &'static str,
    category: &'static str,
    name_fa: &'static str,
    search_key: &'static str,
    price: i64,
    department: &'static str,
    prep: i64,
    description: &'static str,
    image: &'static str,
    sort_order: i64,
) -> DemoProduct {
    DemoProduct {
        id,
        category,
        name_fa,
        search_key,
        price,
        department,
        prep,
        description,
        image,
        sort_order,
    }
}

/// A complete fifty-item demo menu, each item with its own photo in the SPA
/// bundle (`/images/products/*.jpg`), so a fresh container shows a full menu
/// instead of a placeholder card.
const DEMO_PRODUCTS: &[DemoProduct] = &[
    // قهوه و نوشیدنی
    product(
        "demo-product-espresso",
        "demo-cat-coffee",
        "اسپرسو",
        "espresso",
        120_000,
        "demo-barista",
        4,
        "اسپرسو تک‌شات با دانهٔ تازه",
        "/images/products/espresso.webp",
        0,
    ),
    product(
        "demo-product-americano",
        "demo-cat-coffee",
        "آمریکانو",
        "americano",
        135_000,
        "demo-barista",
        4,
        "اسپرسو با آب گرم و عطر ملایم",
        "/images/products/americano.webp",
        1,
    ),
    product(
        "demo-product-latte",
        "demo-cat-coffee",
        "لاته",
        "latte",
        150_000,
        "demo-barista",
        5,
        "شیر بیشتر، عطر ملایم قهوه",
        "/images/products/latte.webp",
        2,
    ),
    product(
        "demo-product-cappuccino",
        "demo-cat-coffee",
        "کاپوچینو",
        "cappuccino",
        145_000,
        "demo-barista",
        5,
        "اسپرسو با شیر بخارپز و فوم مخملی",
        "/images/products/cappuccino.webp",
        3,
    ),
    product(
        "demo-product-flat-white",
        "demo-cat-coffee",
        "فلت وایت",
        "flat-white",
        155_000,
        "demo-barista",
        5,
        "دو شات اسپرسو با شیر مخملی",
        "/images/products/flat-white.webp",
        4,
    ),
    product(
        "demo-product-mocha",
        "demo-cat-coffee",
        "موکا",
        "mocha",
        175_000,
        "demo-barista",
        6,
        "قهوه، شکلات تلخ و خامه",
        "/images/products/mocha.webp",
        5,
    ),
    product(
        "demo-product-macchiato",
        "demo-cat-coffee",
        "ماکیاتو",
        "macchiato",
        140_000,
        "demo-barista",
        4,
        "اسپرسو با لکهٔ شیر",
        "/images/products/macchiato.webp",
        6,
    ),
    product(
        "demo-product-turkish-coffee",
        "demo-cat-coffee",
        "قهوهٔ ترک",
        "turkish-coffee",
        110_000,
        "demo-barista",
        6,
        "دم‌آوری سنتی روی شعلهٔ آرام",
        "/images/products/turkish-coffee.webp",
        7,
    ),
    product(
        "demo-product-matcha-latte",
        "demo-cat-coffee",
        "ماچا لاته",
        "matcha-latte",
        185_000,
        "demo-barista",
        5,
        "ماچای ژاپنی با شیر گرم",
        "/images/products/matcha-latte.webp",
        8,
    ),
    // نوشیدنی سرد
    product(
        "demo-product-iced-latte",
        "demo-cat-cold",
        "آیس لاته",
        "iced-latte",
        165_000,
        "demo-barista",
        5,
        "اسپرسو، شیر سرد و یخ",
        "/images/products/iced-latte.webp",
        0,
    ),
    product(
        "demo-product-iced-americano",
        "demo-cat-cold",
        "آیس آمریکانو",
        "iced-americano",
        145_000,
        "demo-barista",
        4,
        "اسپرسو روی یخ",
        "/images/products/iced-americano.webp",
        1,
    ),
    product(
        "demo-product-cold-brew",
        "demo-cat-cold",
        "کلد برو",
        "cold-brew",
        175_000,
        "demo-barista",
        3,
        "دم سرد دوازده ساعته",
        "/images/products/cold-brew.webp",
        2,
    ),
    product(
        "demo-product-iced-mocha",
        "demo-cat-cold",
        "آیس موکا",
        "iced-mocha",
        190_000,
        "demo-barista",
        6,
        "قهوه، شکلات و یخ",
        "/images/products/iced-mocha.webp",
        3,
    ),
    product(
        "demo-product-frappe",
        "demo-cat-cold",
        "فراپه قهوه",
        "frappe",
        205_000,
        "demo-barista",
        6,
        "قهوهٔ یخ‌زده با خامه",
        "/images/products/frappe.webp",
        4,
    ),
    product(
        "demo-product-iced-green-tea",
        "demo-cat-cold",
        "چای سبز سرد",
        "iced-green-tea",
        130_000,
        "demo-barista",
        4,
        "چای سبز دم‌کشیده با یخ و نعناع",
        "/images/products/iced-green-tea.webp",
        5,
    ),
    // چای و دمنوش
    product(
        "demo-product-black-tea",
        "demo-cat-tea",
        "چای سیاه",
        "black-tea",
        65_000,
        "demo-barista",
        4,
        "چای سیاه تازه‌دم با نبات",
        "/images/products/black-tea.webp",
        0,
    ),
    product(
        "demo-product-saffron-tea",
        "demo-cat-tea",
        "چای زعفران",
        "saffron-tea",
        95_000,
        "demo-barista",
        5,
        "چای با زعفران و هل",
        "/images/products/saffron-tea.webp",
        1,
    ),
    product(
        "demo-product-mint-tea",
        "demo-cat-tea",
        "دمنوش نعناع",
        "mint-tea",
        70_000,
        "demo-barista",
        5,
        "نعناع تازه و آب جوش",
        "/images/products/mint-tea.webp",
        2,
    ),
    product(
        "demo-product-masala-chai",
        "demo-cat-tea",
        "چای ماسالا",
        "masala-chai",
        105_000,
        "demo-barista",
        6,
        "چای شیر با ادویهٔ گرم",
        "/images/products/masala-chai.webp",
        3,
    ),
    // آبمیوه و شیک
    product(
        "demo-product-lemonade",
        "demo-cat-juice",
        "لیموناد",
        "lemonade",
        120_000,
        "demo-barista",
        4,
        "لیموی تازه، نعناع و سودا",
        "/images/products/lemonade.webp",
        0,
    ),
    product(
        "demo-product-mojito",
        "demo-cat-juice",
        "موهیتو",
        "mojito",
        135_000,
        "demo-barista",
        4,
        "نعناع، لیمو و سودا",
        "/images/products/mojito.webp",
        1,
    ),
    product(
        "demo-product-orange-juice",
        "demo-cat-juice",
        "آب پرتقال",
        "orange-juice",
        110_000,
        "demo-barista",
        3,
        "پرتقال تازه و سرد",
        "/images/products/orange-juice.webp",
        2,
    ),
    product(
        "demo-product-strawberry-shake",
        "demo-cat-juice",
        "شیک توت‌فرنگی",
        "strawberry-shake",
        165_000,
        "demo-barista",
        5,
        "توت‌فرنگی با شیر و بستنی",
        "/images/products/strawberry-shake.webp",
        3,
    ),
    product(
        "demo-product-mango-smoothie",
        "demo-cat-juice",
        "اسموتی انبه",
        "mango-smoothie",
        175_000,
        "demo-barista",
        5,
        "انبه، ماست و یخ",
        "/images/products/mango-smoothie.webp",
        4,
    ),
    product(
        "demo-product-saffron-lemonade",
        "demo-cat-juice",
        "لیموناد زعفرانی",
        "saffron-lemonade",
        145_000,
        "demo-barista",
        4,
        "لیمو، زعفران و عسل",
        "/images/products/saffron-lemonade.webp",
        5,
    ),
    // صبحانه
    product(
        "demo-product-omelet",
        "demo-cat-breakfast",
        "املت گوجه",
        "omelet",
        195_000,
        "demo-kitchen",
        10,
        "گوجه، تخم‌مرغ و نان تازه",
        "/images/products/omelet.webp",
        0,
    ),
    product(
        "demo-product-avocado-toast",
        "demo-cat-breakfast",
        "نان آووکادو",
        "avocado-toast",
        210_000,
        "demo-kitchen",
        8,
        "آووکادو، تخم‌مرغ آب‌پز و نان ترش",
        "/images/products/avocado-toast.webp",
        1,
    ),
    product(
        "demo-product-shakshuka",
        "demo-cat-breakfast",
        "شاکشوکا",
        "shakshuka",
        225_000,
        "demo-kitchen",
        14,
        "تخم‌مرغ در سس گوجه و ادویه",
        "/images/products/shakshuka.webp",
        2,
    ),
    product(
        "demo-product-pancakes",
        "demo-cat-breakfast",
        "پنکیک",
        "pancakes",
        185_000,
        "demo-kitchen",
        12,
        "پنکیک با کره و شربت افرا",
        "/images/products/pancakes.webp",
        3,
    ),
    product(
        "demo-product-french-toast",
        "demo-cat-breakfast",
        "تست فرانسوی",
        "french-toast",
        175_000,
        "demo-kitchen",
        10,
        "نان تست، دارچین و توت",
        "/images/products/french-toast.webp",
        4,
    ),
    // غذای اصلی
    product(
        "demo-product-alfredo-pasta",
        "demo-cat-mains",
        "پاستا آلفردو",
        "alfredo-pasta",
        320_000,
        "demo-kitchen",
        18,
        "پاستا با سس سفید و مرغ گریل",
        "/images/products/alfredo-pasta.webp",
        0,
    ),
    product(
        "demo-product-margherita-pizza",
        "demo-cat-mains",
        "پیتزا مارگاریتا",
        "margherita-pizza",
        340_000,
        "demo-kitchen",
        20,
        "خمیر تازه، موزارلا و ریحان",
        "/images/products/margherita-pizza.webp",
        1,
    ),
    product(
        "demo-product-mushroom-risotto",
        "demo-cat-mains",
        "ریزوتو قارچ",
        "mushroom-risotto",
        310_000,
        "demo-kitchen",
        18,
        "برنج آربوریو با قارچ و پارمزان",
        "/images/products/mushroom-risotto.webp",
        2,
    ),
    product(
        "demo-product-lasagna",
        "demo-cat-mains",
        "لازانیا",
        "lasagna",
        350_000,
        "demo-kitchen",
        22,
        "لایه‌های پاستا، گوشت و بشامل",
        "/images/products/lasagna.webp",
        3,
    ),
    product(
        "demo-product-citrus-chicken",
        "demo-cat-mains",
        "مرغ لیمو و زعفران",
        "citrus-chicken",
        365_000,
        "demo-kitchen",
        20,
        "سینهٔ مرغ گریل با برنج زعفرانی",
        "/images/products/citrus-chicken.webp",
        4,
    ),
    product(
        "demo-product-caesar-salad",
        "demo-cat-mains",
        "سالاد سزار",
        "caesar-salad",
        235_000,
        "demo-kitchen",
        10,
        "کاهو، مرغ، نان تست و سس سزار",
        "/images/products/caesar-salad.webp",
        5,
    ),
    // کیک و غذا
    product(
        "demo-product-cheesecake",
        "demo-cat-food",
        "چیزکیک",
        "cheesecake",
        185_000,
        "demo-kitchen",
        3,
        "چیزکیک نیویورکی با سس تمشک",
        "/images/products/cheesecake.webp",
        0,
    ),
    product(
        "demo-product-brownie",
        "demo-cat-food",
        "براونی",
        "brownie",
        145_000,
        "demo-kitchen",
        4,
        "براونی شکلاتی گرم",
        "/images/products/brownie.webp",
        1,
    ),
    product(
        "demo-product-tiramisu",
        "demo-cat-food",
        "تیرامیسو",
        "tiramisu",
        195_000,
        "demo-kitchen",
        3,
        "ماسکارپونه، قهوه و کاکائو",
        "/images/products/tiramisu.webp",
        2,
    ),
    product(
        "demo-product-carrot-cake",
        "demo-cat-food",
        "کیک هویج",
        "carrot-cake",
        175_000,
        "demo-kitchen",
        3,
        "کیک هویج با فراستینگ پنیر",
        "/images/products/carrot-cake.webp",
        3,
    ),
    product(
        "demo-product-croissant",
        "demo-cat-food",
        "کروسان کره",
        "croissant",
        95_000,
        "demo-kitchen",
        2,
        "کروسان ورقه‌ای با کره",
        "/images/products/croissant.webp",
        4,
    ),
    product(
        "demo-product-chocolate-cookie",
        "demo-cat-food",
        "کوکی شکلاتی",
        "chocolate-cookie",
        65_000,
        "demo-kitchen",
        2,
        "کوکی با تکه‌های شکلات تلخ",
        "/images/products/chocolate-cookie.webp",
        5,
    ),
    product(
        "demo-product-baklava",
        "demo-cat-food",
        "باقلوا",
        "baklava",
        110_000,
        "demo-kitchen",
        2,
        "باقلوا با پسته",
        "/images/products/baklava.webp",
        6,
    ),
    product(
        "demo-product-macaron",
        "demo-cat-food",
        "ماکارون",
        "macaron",
        45_000,
        "demo-kitchen",
        2,
        "ماکارون بادام، سه عدد",
        "/images/products/macaron.webp",
        7,
    ),
    product(
        "demo-product-panna-cotta",
        "demo-cat-food",
        "پانا کوتا",
        "panna-cotta",
        165_000,
        "demo-kitchen",
        3,
        "پانا کوتای وانیل با سس توت",
        "/images/products/panna-cotta.webp",
        8,
    ),
    product(
        "demo-product-chicken-sandwich",
        "demo-cat-food",
        "ساندویچ مرغ",
        "chicken-sandwich",
        240_000,
        "demo-kitchen",
        12,
        "مرغ گریل، سبزیجات تازه و نان تست",
        "/images/products/chicken-sandwich.webp",
        9,
    ),
    product(
        "demo-product-beef-burger",
        "demo-cat-food",
        "برگر گوساله",
        "beef-burger",
        295_000,
        "demo-kitchen",
        15,
        "برگر گوساله، پنیر چدار و سیب‌زمینی",
        "/images/products/beef-burger.webp",
        10,
    ),
    product(
        "demo-product-club-sandwich",
        "demo-cat-food",
        "ساندویچ کلاب",
        "club-sandwich",
        265_000,
        "demo-kitchen",
        12,
        "مرغ، تخم‌مرغ و سیب‌زمینی",
        "/images/products/club-sandwich.webp",
        11,
    ),
    product(
        "demo-product-grilled-cheese",
        "demo-cat-food",
        "ساندویچ پنیر گریل",
        "grilled-cheese",
        175_000,
        "demo-kitchen",
        8,
        "پنیر ذوب‌شده در نان تست",
        "/images/products/grilled-cheese.webp",
        12,
    ),
    product(
        "demo-product-tuna-sandwich",
        "demo-cat-food",
        "ساندویچ تن ماهی",
        "tuna-sandwich",
        215_000,
        "demo-kitchen",
        10,
        "تن ماهی، کرفس و مایونز",
        "/images/products/tuna-sandwich.webp",
        13,
    ),
];

/// The JPEG path this seed wrote before 0.2.6, so those rows can move to WebP.
fn legacy_image(image: &str) -> String {
    image
        .strip_suffix(".webp")
        .map(|stem| format!("{stem}.jpg"))
        .unwrap_or_default()
}

/// Departments, categories and the products themselves. Safe to run on an
/// existing installation: every insert is idempotent and a photo the
/// administrator chose is never replaced.
async fn seed_demo_catalog(tx: &mut Transaction<'_, Any>, now: &str) -> Result<()> {
    for (id, key, name_fa, kind) in [
        ("demo-barista", "barista", "باریستا", "barista"),
        ("demo-kitchen", "kitchen", "آشپزخانه", "kitchen"),
    ] {
        sqlx::query(
            "INSERT INTO departments (id, key, name_fa, kind, created_at)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(key)
        .bind(name_fa)
        .bind(kind)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }

    for &(id, name_fa, slug, sort_order) in DEMO_CATEGORIES {
        sqlx::query(
            "INSERT INTO categories (id, name_fa, slug, sort_order, created_at)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(name_fa)
        .bind(slug)
        .bind(sort_order)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }

    for item in DEMO_PRODUCTS {
        sqlx::query(
            "INSERT INTO products
               (id, category_id, name_fa, search_key, description_fa, base_price,
                department_id, prep_minutes, sort_order, image_url, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11)
             ON CONFLICT DO NOTHING",
        )
        .bind(item.id)
        .bind(item.category)
        .bind(item.name_fa)
        .bind(item.search_key)
        .bind(item.description)
        .bind(item.price)
        .bind(item.department)
        .bind(item.prep)
        .bind(item.sort_order)
        .bind(item.image)
        .bind(now)
        .execute(&mut **tx)
        .await?;

        // A volume seeded before the demo photos existed gets them now, and a
        // photo this seed wrote itself (the JPEGs of 0.2.5) is upgraded to the
        // smaller WebP file. Only an empty column or our own exact path is
        // touched, so an administrator's own picture always wins.
        sqlx::query(
            "UPDATE products SET image_url = $1
              WHERE id = $2
                AND (image_url IS NULL OR image_url = '' OR image_url = $3)",
        )
        .bind(item.image)
        .bind(item.id)
        .bind(legacy_image(item.image))
        .execute(&mut **tx)
        .await?;
    }

    sqlx::query(
        "INSERT INTO option_groups (id, product_id, name_fa, min_select, max_select, is_required, sort_order)
         VALUES ('demo-group-milk', 'demo-product-cappuccino', 'نوع شیر', 1, 1, 1, 0)
         ON CONFLICT DO NOTHING",
    )
    .execute(&mut **tx)
    .await?;
    for (id, name_fa, price_delta, sort_order) in [
        ("demo-option-whole", "شیر کامل", 0_i64, 0_i64),
        ("demo-option-almond", "شیر بادام", 10_000, 1),
    ] {
        sqlx::query(
            "INSERT INTO product_options (id, option_group_id, name_fa, price_delta, sort_order)
             VALUES ($1, 'demo-group-milk', $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(name_fa)
        .bind(price_delta)
        .bind(sort_order)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query(
        "INSERT INTO extras (id, name_fa, price) VALUES ('demo-extra-shot', 'شات اضافه', 5000)
         ON CONFLICT DO NOTHING",
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO product_extras (product_id, extra_id)
         VALUES ('demo-product-cappuccino', 'demo-extra-shot') ON CONFLICT DO NOTHING",
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}

/// The demo floor plan and its three QR tables. Only a brand-new installation
/// gets these: an existing one may have deleted the demo tables on purpose, and
/// `apply_demo_catalog` must never bring them back.
async fn seed_demo_tables(tx: &mut Transaction<'_, Any>, now: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO floors (id, name_fa, sort_order, created_at)
         VALUES ('demo-floor', 'سالن اصلی', 0, $1) ON CONFLICT DO NOTHING",
    )
    .bind(now)
    .execute(&mut **tx)
    .await?;

    for (index, (id, code, name_fa)) in [
        ("demo-table-1", "T1", "میز یک"),
        ("demo-table-2", "T2", "میز دو"),
        ("demo-table-3", "T3", "میز سه"),
    ]
    .into_iter()
    .enumerate()
    {
        let token = format!("demo-table-{}", index + 1);
        sqlx::query(
            "INSERT INTO dining_tables (id, floor_id, code, name_fa, capacity, qr_token, created_at, updated_at)
             VALUES ($1, 'demo-floor', $2, $3, 4, $4, $5, $5) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(code)
        .bind(name_fa)
        .bind(&token)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO qr_codes (id, kind, token, table_id, label, created_at)
             VALUES ($1, 'table', $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(format!("demo-qr-{}", index + 1))
        .bind(&token)
        .bind(id)
        .bind(name_fa)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}

/// Brings the demo catalog up to date on an installation that already has an
/// administrator, where `seed_database` never runs again. Returns how many
/// products were added; existing rows, prices and photos are untouched.
pub async fn apply_demo_catalog(database: &Database) -> Result<u64> {
    let now = now_iso();
    let mut tx = database.pool.begin().await?;
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM products")
        .fetch_one(&mut *tx)
        .await?;
    seed_demo_catalog(&mut tx, &now).await?;
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM products")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(after.saturating_sub(before) as u64)
}

async fn grant_role_subset(
    tx: &mut Transaction<'_, Any>,
    role_ids: &HashMap<String, String>,
    permission_ids: &HashMap<String, String>,
    role: &str,
    permissions: &[&str],
) -> Result<()> {
    let Some(role_id) = role_ids.get(role) else {
        return Ok(());
    };
    for key in permissions {
        let Some(permission_id) = permission_ids.get(*key) else {
            continue;
        };
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(role_id)
        .bind(permission_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[allow(dead_code)]
fn _assert_module_key(key: ModuleKey) -> &'static str {
    key.as_str()
}
