# The Laravel page's samples about stored documents: reading one on the
# server, the app's relationship to them, and encryption. The rest are in
# LaravelPageHelper.
module LaravelStorageHelper
  def sample_laravel_read
    code_block "rust", <<~RUST
      use yrby_laravel::ProseMirror;

      // GET /posts/{post}: the post as a page to read, with no editor
      pub async fn show(post: Post, yrby: Inject<Yrby>) -> laravel::Result<View> {
          let doc = yrby.y_doc_for(&post, "body").await?;
          let tiptap = ProseMirror::tiptap();
          Ok(view("post", data! {
              title => &post.title,
              body => tiptap.to_html(&doc).unwrap_or_default(),
              preview => tiptap.to_text(&doc).unwrap_or_default(),
          }))
      }
    RUST
  end

  def sample_laravel_relationship
    code_block "rust", <<~RUST
      // Every model in this app that has yrby documents.
      #[morph]
      pub enum Documented {
          Post(Post),
      }

      // A row of yrby's y_documents table, as a model of your own.
      #[model(table = "y_documents")]
      pub struct Document {
          pub id: i64,
          pub key: String,
          pub record_type: Option<MorphType<Documented>>,
          pub record_id: Option<i64>,
          pub name: Option<String>,
          pub created_at: Timestamp,
          pub updated_at: Timestamp,
          #[morph_to]
          pub record: MorphTo<Option<Documented>>,
      }

      // On Post:
      #[morph_many(Document::record)]
      pub documents: MorphMany<Document>,
    RUST
  end

  def sample_laravel_documents
    code_block "rust", <<~RUST
      // Every document of one post: its body, its summary, and so on.
      let documents = post.documents().order_by(Document::id.asc()).get().await?;
    RUST
  end

  def sample_laravel_encrypted
    code_block "rust", <<~RUST
      impl Collaborative for Post {
          const DOCUMENTS: &'static [DocumentOptions] =
              &[DocumentOptions::new("body").encrypted()];
      }
    RUST
  end
end
