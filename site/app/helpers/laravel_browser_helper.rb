# The Laravel page's samples for the browser side: the tag, the element and
# the React hook. See LaravelPageHelper for why they live in Ruby.
module LaravelBrowserHelper
  def sample_laravel_tag
    code_block "rust", <<~RUST
      // the page's handler
      view("post", data! { body => post.document("body") })
    RUST
  end

  def sample_laravel_tag_view
    code_block "html", <<~HTML
      {{ yrby_document(body) }}
    HTML
  end

  def sample_laravel_element
    code_block "js", <<~JS
      import "yrby-laravel/element";

      // Once for the whole app, whatever the model.
      document.addEventListener("yrby:synced", ({ target, detail }) => {
        const editor = new Editor({
          element: target,
          extensions: [
            StarterKit.configure({ undoRedo: false }),
            Collaboration.configure({ document: detail.doc }),
            CollaborationCaret.configure({ provider: detail.provider, user: detail.user }),
          ],
        });
        detail.signal.addEventListener("abort", () => editor.destroy(), { once: true });
      });
    JS
  end

  def sample_laravel_browser
    code_block "js", <<~TSX
      import { useDocument } from "yrby-laravel/react";

      // The handler passed props! { body => post.document("body") }.
      export default function Post({ body, user }) {
        const { document, refused } = useDocument(body, { user });

        // null until the document has caught up with the server
        return document && <Editor document={document} user={user} editable={!refused} />;
      }

      function Editor({ document, user, editable }) {
        const editor = useEditor({
          editable,
          extensions: [
            StarterKit.configure({ undoRedo: false }),
            Collaboration.configure({ document: document.doc }),
            CollaborationCaret.configure({ provider: document.provider, user }),
          ],
        }, [document]);
        return <EditorContent editor={editor} />;
      }
    TSX
  end
end
